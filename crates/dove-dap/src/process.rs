//! The processes the attach picker lists, and which runtime each runs on
//! (so the right adapter attaches to it).

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::adapter::Language;

/// A running process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
    pub exe: Option<PathBuf>,
    /// Its command line, arguments separated by spaces.
    pub command: String,
    /// Resident memory, in bytes.
    pub memory: u64,
}

/// The processes dove may attach to: all but the idle and system processes
/// and dove itself, by name then pid.
pub fn list() -> Vec<ProcessInfo> {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        ProcessRefreshKind::new()
            .with_memory()
            .with_exe(UpdateKind::OnlyIfNotSet)
            .with_cmd(UpdateKind::OnlyIfNotSet),
    );
    let own = std::process::id();
    let mut processes: Vec<ProcessInfo> = system
        .processes()
        .iter()
        .map(|(pid, process)| (pid.as_u32(), process))
        .filter(|(pid, _)| !matches!(*pid, 0 | 4) && *pid != own)
        .map(|(pid, process)| ProcessInfo {
            pid,
            name: process.name().to_string_lossy().into_owned(),
            exe: process.exe().map(Path::to_path_buf),
            command: process
                .cmd()
                .iter()
                .map(|arg| {
                    let arg = arg.to_string_lossy();
                    if arg.contains(' ') { format!("\"{arg}\"") } else { arg.into_owned() }
                })
                .collect::<Vec<_>>()
                .join(" "),
            memory: process.memory(),
        })
        .collect();
    processes.sort_by_cached_key(|process| (process.name.to_lowercase(), process.pid));
    processes
}

/// The runtime `process` runs on: Python and node by their interpreter,
/// .NET by `dotnet`, a CLR header or a `<name>.runtimeconfig.json` beside the
/// executable, Go by the build info Go links into every binary; anything
/// else is native code.
pub fn language_of(process: &ProcessInfo) -> Language {
    let name = process.name.to_ascii_lowercase();
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    if stem.starts_with("python") {
        return Language::Python;
    }
    if stem == "node" {
        return Language::JavaScript;
    }
    if stem == "dotnet" {
        return Language::CSharp;
    }
    let Some(exe) = &process.exe else {
        return Language::Cpp;
    };
    let runtime_config = exe
        .file_stem()
        .map(|stem| exe.with_file_name(format!("{}.runtimeconfig.json", stem.to_string_lossy())));
    if runtime_config.is_some_and(|path| path.is_file()) || has_clr_header(exe).unwrap_or(false) {
        return Language::CSharp;
    }
    if is_go_binary(exe).unwrap_or(false) {
        return Language::Go;
    }
    Language::Cpp
}

/// Whether `path` is a PE image with a CLR (COM descriptor) data directory:
/// a .NET assembly.
fn has_clr_header(path: &Path) -> io::Result<bool> {
    let mut file = File::open(path)?;
    let mut dos = [0u8; 64];
    if file.read_exact(&mut dos).is_err() || &dos[..2] != b"MZ" {
        return Ok(false);
    }
    let pe = u32::from_le_bytes([dos[0x3c], dos[0x3d], dos[0x3e], dos[0x3f]]) as u64;
    file.seek(SeekFrom::Start(pe))?;
    // Signature, the COFF header and the optional header up to its data
    // directories (PE32+'s is the longer).
    let mut header = vec![0u8; 4 + 20 + 112 + 16 * 8];
    let read = read_up_to(&mut file, &mut header)?;
    let header = &header[..read];
    if header.len() < 24 + 2 || &header[..4] != b"PE\0\0" {
        return Ok(false);
    }
    let u16_at = |at: usize| header.get(at..at + 2).map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]));
    let u32_at = |at: usize| {
        header
            .get(at..at + 4)
            .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let optional = 24;
    let optional_size = u16_at(20).unwrap_or(0) as usize;
    let (count_at, directories_at) = match u16_at(optional) {
        Some(0x10b) => (optional + 92, optional + 96),
        Some(0x20b) => (optional + 108, optional + 112),
        _ => return Ok(false),
    };
    const COM_DESCRIPTOR: usize = 14;
    let count = u32_at(count_at).unwrap_or(0) as usize;
    let entry = directories_at + COM_DESCRIPTOR * 8;
    if count <= COM_DESCRIPTOR || entry + 8 > optional + optional_size {
        return Ok(false);
    }
    Ok(matches!((u32_at(entry), u32_at(entry + 4)), (Some(rva), Some(size)) if rva != 0 && size != 0))
}

/// Whether `path` carries the `\xff Go buildinf:` header Go links into
/// every binary it builds. Read a chunk at a time.
fn is_go_binary(path: &Path) -> io::Result<bool> {
    const MAGIC: &[u8] = b"\xff Go buildinf:";
    let mut file = File::open(path)?;
    let mut buffer = vec![0u8; 256 * 1024];
    // The bytes kept from the previous chunk, in case the magic straddles.
    let mut kept = 0;
    loop {
        let read = file.read(&mut buffer[kept..])?;
        if read == 0 {
            return Ok(false);
        }
        let filled = kept + read;
        if buffer[..filled].windows(MAGIC.len()).any(|window| window == MAGIC) {
            return Ok(true);
        }
        kept = (MAGIC.len() - 1).min(filled);
        buffer.copy_within(filled - kept..filled, 0);
    }
}

fn read_up_to(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn process(name: &str, exe: Option<PathBuf>) -> ProcessInfo {
        ProcessInfo {
            pid: 10,
            name: name.into(),
            exe,
            command: name.into(),
            memory: 0,
        }
    }

    /// A minimal PE32+ image: DOS header, PE signature, COFF header and an
    /// optional header with 16 data directories, the CLR one set when
    /// `clr`.
    fn pe(clr: bool) -> Vec<u8> {
        let mut image = vec![0u8; 0x80];
        image[..2].copy_from_slice(b"MZ");
        image[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        image.extend_from_slice(b"PE\0\0");
        let mut coff = [0u8; 20];
        coff[16..18].copy_from_slice(&(112u16 + 16 * 8).to_le_bytes());
        image.extend_from_slice(&coff);
        let mut optional = vec![0u8; 112 + 16 * 8];
        optional[..2].copy_from_slice(&0x20bu16.to_le_bytes());
        optional[108..112].copy_from_slice(&16u32.to_le_bytes());
        if clr {
            let entry = 112 + 14 * 8;
            optional[entry..entry + 4].copy_from_slice(&0x2008u32.to_le_bytes());
            optional[entry + 4..entry + 8].copy_from_slice(&0x48u32.to_le_bytes());
        }
        image.extend_from_slice(&optional);
        image.extend_from_slice(&[0u8; 512]);
        image
    }

    #[test]
    fn interpreters_by_name() {
        assert_eq!(language_of(&process("python3.12", None)), Language::Python);
        assert_eq!(language_of(&process("pythonw.exe", None)), Language::Python);
        assert_eq!(language_of(&process("node.exe", None)), Language::JavaScript);
        assert_eq!(language_of(&process("dotnet", None)), Language::CSharp);
        assert_eq!(language_of(&process("nginx", None)), Language::Cpp);
    }

    #[test]
    fn dotnet_assemblies() {
        let dir = tempfile::tempdir().unwrap();
        let assembly = dir.path().join("Kestrel.exe");
        fs::write(&assembly, pe(true)).unwrap();
        assert!(has_clr_header(&assembly).unwrap());
        assert_eq!(language_of(&process("Kestrel.exe", Some(assembly))), Language::CSharp);

        let native = dir.path().join("native.exe");
        fs::write(&native, pe(false)).unwrap();
        assert!(!has_clr_header(&native).unwrap());
        assert_eq!(language_of(&process("native.exe", Some(native.clone()))), Language::Cpp);

        // An apphost: native, but with its runtime config beside it.
        fs::write(dir.path().join("native.runtimeconfig.json"), "{}").unwrap();
        assert_eq!(language_of(&process("native.exe", Some(native))), Language::CSharp);

        let truncated = dir.path().join("short.exe");
        fs::write(&truncated, b"MZ").unwrap();
        assert!(!has_clr_header(&truncated).unwrap());
    }

    #[test]
    fn go_binaries() {
        let dir = tempfile::tempdir().unwrap();
        // The magic straddling a chunk boundary.
        let mut image = vec![0u8; 256 * 1024 - 5];
        image.extend_from_slice(b"\xff Go buildinf:\x08\x02");
        image.extend_from_slice(&[0u8; 100]);
        let go = dir.path().join("api");
        fs::write(&go, &image).unwrap();
        assert_eq!(language_of(&process("api", Some(go))), Language::Go);

        let native = dir.path().join("server");
        fs::write(&native, vec![0xffu8; 300 * 1024]).unwrap();
        assert_eq!(language_of(&process("server", Some(native))), Language::Cpp);
    }

    #[test]
    fn lists_processes_but_not_dove() {
        let processes = list();
        assert!(!processes.is_empty());
        assert!(processes.iter().all(|process| process.pid != std::process::id() && process.pid != 0));
        let keys: Vec<(String, u32)> = processes.iter().map(|process| (process.name.to_lowercase(), process.pid)).collect();
        assert!(keys.windows(2).all(|pair| pair[0] <= pair[1]));
    }
}
