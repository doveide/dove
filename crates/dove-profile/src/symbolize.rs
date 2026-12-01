//! Source lines (and inlined calls) for native frames, from the binaries'
//! debug info through `llvm-symbolizer` (DWARF and PDB alike).
//!
//! samply's symbol sidecar names each function but gives no line per
//! address, so hot lines need this. Frames whose module is on disk are
//! looked up in one `llvm-symbolizer` run per module; a frame inside
//! inlined calls becomes one frame per inlining level, outermost first,
//! and stacks are rebuilt around them.

use std::{
    collections::HashMap,
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use object::{Object as _, read::File as ObjectFile};
use serde::Deserialize;

use crate::model::{Builder, Profile};

/// Binaries bigger than this are not read for their image base.
const MAX_BINARY: u64 = 1 << 30;

/// Where `llvm-symbolizer` is: on `PATH`, or where LLVM installs.
pub fn find_symbolizer() -> Option<PathBuf> {
    if let Some(path) = dove_build::which("llvm-symbolizer") {
        return Some(path);
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(dir) = std::env::var_os(var) {
                candidates.push(PathBuf::from(dir).join("LLVM").join("bin").join("llvm-symbolizer.exe"));
            }
        }
    } else {
        candidates.push(PathBuf::from("/opt/homebrew/opt/llvm/bin/llvm-symbolizer"));
        candidates.push(PathBuf::from("/usr/local/opt/llvm/bin/llvm-symbolizer"));
        for version in (14..=24).rev() {
            candidates.push(PathBuf::from(format!("/usr/bin/llvm-symbolizer-{version}")));
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

/// System libraries: their debug info is not on disk, and nobody opens
/// their source.
fn is_system(path: &Path) -> bool {
    let text = path.to_string_lossy().to_ascii_lowercase().replace('\\', "/");
    text.contains("/windows/system32/")
        || text.contains("/windows/syswow64/")
        || text.contains("/windows/winsxs/")
        || text.starts_with("/usr/lib/")
        || text.starts_with("/lib/")
        || text.starts_with("/lib64/")
        || text.starts_with("/system/")
        || text.starts_with("/usr/lib64/")
        || text.starts_with("[")
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reply {
    #[serde(default)]
    symbol: Vec<ReplyFrame>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ReplyFrame {
    #[serde(default)]
    function_name: String,
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    line: u32,
    #[serde(default)]
    start_line: u32,
}

/// One level of what an address resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub function: String,
    pub file: Option<PathBuf>,
    pub line: u32,
    pub start_line: u32,
}

/// `llvm-symbolizer`'s answer for each of `addresses` (absolute, as the
/// binary's sections are laid out), innermost inlining level first; empty
/// where it knew nothing.
pub fn symbolize(symbolizer: &Path, binary: &Path, addresses: &[u64]) -> std::io::Result<Vec<Vec<Resolved>>> {
    let mut command = Command::new(symbolizer);
    command
        .arg(format!("--obj={}", binary.display()))
        .args(["--output-style=JSON", "--inlines", "--demangle"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(crate::CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let input: String = addresses.iter().map(|address| format!("0x{address:x}\n")).collect();
    // Write on a thread: the replies fill the pipe while we write.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let stdout = child.stdout.take().expect("piped stdout");
    let mut out = Vec::with_capacity(addresses.len());
    for line in BufReader::new(stdout).lines() {
        let line = line?;
        let frames = serde_json::from_str::<Reply>(&line)
            .map(|reply| {
                reply
                    .symbol
                    .into_iter()
                    .filter(|frame| !frame.function_name.is_empty() && frame.function_name != "??")
                    .map(|frame| Resolved {
                        function: frame.function_name,
                        file: (!frame.file_name.is_empty() && frame.file_name != "??")
                            .then(|| PathBuf::from(frame.file_name)),
                        line: frame.line,
                        start_line: frame.start_line,
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.push(frames);
        if out.len() == addresses.len() {
            break;
        }
    }
    let _ = writer.join();
    let _ = child.kill();
    let _ = child.wait();
    out.resize(addresses.len(), Vec::new());
    Ok(out)
}

/// The image base samply's addresses are relative to.
fn image_base(binary: &Path) -> Option<u64> {
    if std::fs::metadata(binary).ok()?.len() > MAX_BINARY {
        return None;
    }
    let data = std::fs::read(binary).ok()?;
    let file = ObjectFile::parse(&*data).ok()?;
    Some(file.relative_address_base())
}

/// Resolve the lines (and inlined calls) of every frame with an address in
/// a module on disk. Returns the profile rebuilt with them, and how many
/// frames resolved; the profile is returned as it was when none did.
pub fn resolve(profile: Profile, symbolizer: &Path) -> (Profile, usize) {
    // Frames to look up, per module.
    let mut by_module: HashMap<u32, Vec<u32>> = HashMap::new();
    for (at, frame) in profile.frames.iter().enumerate() {
        let module = profile.funcs[frame.func as usize].module;
        if let (Some(module), Some(_)) = (module, frame.address) {
            by_module.entry(module).or_default().push(at as u32);
        }
    }
    let mut chains: HashMap<u32, Vec<Resolved>> = HashMap::new();
    for (module, frames) in by_module {
        let Some(path) = profile.modules[module as usize].path.as_ref().filter(|path| path.is_file() && !is_system(path))
        else {
            continue;
        };
        let Some(base) = image_base(path) else {
            continue;
        };
        let addresses: Vec<u64> = frames
            .iter()
            .map(|frame| base + profile.frames[*frame as usize].address.unwrap_or(0))
            .collect();
        match symbolize(symbolizer, path, &addresses) {
            Ok(replies) => {
                for (frame, reply) in frames.into_iter().zip(replies) {
                    if !reply.is_empty() {
                        chains.insert(frame, reply);
                    }
                }
            }
            Err(err) => log::warn!("llvm-symbolizer failed on {}: {err}", path.display()),
        }
    }
    let resolved = chains.len();
    if resolved == 0 {
        return (profile, 0);
    }

    let mut builder = Builder::default();
    builder.profile = Profile {
        name: profile.name.clone(),
        source: profile.source,
        kind: profile.kind,
        duration: profile.duration,
        interval: profile.interval,
        threads: profile.threads.clone(),
        ..Profile::default()
    };
    let modules: Vec<u32> = profile
        .modules
        .iter()
        .map(|module| builder.module(&module.name, module.path.clone(), module.debug_path.clone()))
        .collect();
    // Each old frame as its new frames, outermost first.
    let new_frames: Vec<Vec<u32>> = profile
        .frames
        .iter()
        .enumerate()
        .map(|(at, frame)| {
            let func = &profile.funcs[frame.func as usize];
            let module = func.module.map(|module| modules[module as usize]);
            match chains.get(&(at as u32)) {
                Some(chain) => chain
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(depth, level)| {
                        let id = builder.func(&level.function, level.file.clone(), level.start_line, module);
                        // Only the innermost level is at the address.
                        builder.frame(id, level.line, if depth == 0 { frame.address } else { None })
                    })
                    .collect(),
                None => {
                    let id = builder.func(&func.name, func.file.clone(), func.line, module);
                    vec![builder.frame(id, frame.line, frame.address)]
                }
            }
        })
        .collect();
    let mut new_stacks: Vec<u32> = Vec::with_capacity(profile.stacks.len());
    for stack in &profile.stacks {
        let mut parent = stack.parent.map(|parent| new_stacks[parent as usize]);
        for &frame in &new_frames[stack.frame as usize] {
            parent = Some(builder.stack(parent, frame));
        }
        new_stacks.push(parent.expect("a frame has at least one level"));
    }
    for sample in &profile.samples {
        builder.sample(new_stacks[sample.stack as usize], sample.time, sample.weight, sample.thread);
    }
    (builder.finish(), resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_libraries_are_skipped() {
        assert!(is_system(Path::new(r"C:\Windows\System32\ntdll.dll")));
        assert!(is_system(Path::new("/usr/lib/x86_64-linux-gnu/libc.so.6")));
        assert!(is_system(Path::new("[vdso]")));
        assert!(!is_system(Path::new(r"C:\code\app\target\release\app.exe")));
    }
}
