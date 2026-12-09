//! The recorders dove drives, found where their installers put them, and
//! installed on demand: samply from its GitHub release (checksum-verified;
//! `cargo install` where there is no prebuilt), py-spy with pip,
//! dotnet-trace as a .NET tool, and on Windows xperf, unpacked from the
//! Windows SDK's Windows Performance Toolkit installer (pinned and
//! checksum-verified; unpacking needs no administrator rights).

use std::{
    fs::File,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use sha2::{Digest as _, Sha256};

/// A recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Samply,
    PySpy,
    DotnetTrace,
    Go,
    /// The Windows Performance Toolkit's recorder, a current one (see
    /// [`crate::etw`]).
    Xperf,
}

/// The Windows SDK 10.0.26100.1 installer of the Windows Performance
/// Toolkit's command-line tools (xperf, wpr) for this machine's
/// architecture, x64 or arm64, and its SHA-256.
const XPERF_MSI: Option<(&str, &str)> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some((
        "https://download.microsoft.com/download/2/6/f/26f7aa55-ef6f-4882-b19b-a1be0e7328fe/\
        KIT_BUNDLE_WINDOWSSDK_MEDIACREATION/Installers/WPTx64%20(OnecoreUAP)-x64_en-us.msi",
        "5846e4745e4c2a229fdc63f6b8828f197f233efcbc9eb04b08972e7250df2690",
    ))
} else if cfg!(all(windows, target_arch = "aarch64")) {
    Some((
        "https://download.microsoft.com/download/2/6/f/26f7aa55-ef6f-4882-b19b-a1be0e7328fe/\
        KIT_BUNDLE_WINDOWSSDK_MEDIACREATION/Installers/WPTarm64%20(OnecoreUAP)-arm64_en-us.msi",
        "fa336fed599e10bace178402e5f985c5c668b0d42ca66e3b16f73b147cf2ddd8",
    ))
} else {
    None
};
/// Why dove can't install xperf here.
const XPERF_UNSUPPORTED: &str = "dove installs xperf on x64 and arm64 Windows only";

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::Samply => "samply",
            Tool::PySpy => "py-spy",
            Tool::DotnetTrace => "dotnet-trace",
            Tool::Go => "go",
            Tool::Xperf => "xperf",
        }
    }

    /// Where it is installed: on `PATH`, in dove's tools folder, or where
    /// its installer puts it. xperf only counts when current (an old one
    /// first on `PATH` is passed over). Touches the file system and runs
    /// xperf: off the main thread.
    pub fn find(self) -> Option<PathBuf> {
        if self == Tool::Xperf {
            return crate::etw::find_xperf().filter(|xperf| xperf.is_current()).map(|xperf| xperf.path);
        }
        if let Some(path) = dove_os::paths::find_program(self.name()) {
            return Some(path);
        }
        let exe = dove_os::paths::exe;
        let home = dove_home::home_dir();
        let mut candidates = vec![tools_dir().join(self.name()).join(exe(self.name()))];
        match self {
            Tool::Samply => {
                if let Some(home) = &home {
                    candidates.push(home.join(".cargo").join("bin").join(exe("samply")));
                }
            }
            Tool::PySpy => {
                if let Some(home) = &home {
                    candidates.push(home.join(".local").join("bin").join("py-spy"));
                }
                // pip --user on Windows: %APPDATA%\Python\PythonXY\Scripts.
                if let Some(data) = dove_home::data_dir() {
                    let python = data.join("Python");
                    if let Ok(entries) = std::fs::read_dir(&python) {
                        for entry in entries.flatten() {
                            candidates.push(entry.path().join("Scripts").join(exe("py-spy")));
                        }
                    }
                }
            }
            Tool::DotnetTrace => {
                if let Some(home) = &home {
                    candidates.push(home.join(".dotnet").join("tools").join(exe("dotnet-trace")));
                }
            }
            // Go's install folders are among `find_program`'s.
            Tool::Go | Tool::Xperf => {}
        }
        candidates.into_iter().find(|path| path.is_file())
    }

    /// How it would be installed, or why it can't be.
    pub fn install_plan(self) -> Result<String, String> {
        match self {
            Tool::Samply => match prebuilt_target() {
                Some(_) => Ok("Download samply from its GitHub release".into()),
                None => dove_os::paths::find_program("cargo")
                    .map(|_| "Build samply with cargo install: it publishes no build for this machine".into())
                    .ok_or_else(|| SAMPLY_NEEDS_CARGO.into()),
            },
            Tool::PySpy => {
                python().map(|_| "Install py-spy with pip".into()).ok_or_else(|| "py-spy needs Python with pip to install".into())
            }
            Tool::DotnetTrace => dove_os::paths::find_program("dotnet")
                .map(|_| "Install dotnet-trace as a .NET tool".into())
                .ok_or_else(|| "dotnet-trace needs the .NET SDK to install".into()),
            Tool::Go => Err("Install Go from https://go.dev/dl/".into()),
            Tool::Xperf => match XPERF_MSI {
                Some(_) => Ok("Download xperf from Microsoft's Windows SDK".into()),
                None => Err(XPERF_UNSUPPORTED.into()),
            },
        }
    }
}

/// Where dove keeps tools it downloaded.
pub fn tools_dir() -> PathBuf {
    dove_home::data_local_dir().unwrap_or_else(std::env::temp_dir).join("dove").join("tools")
}

/// An install's progress.
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    /// Bytes downloaded of the total.
    Download { done: u64, total: Option<u64> },
    /// A line from an installer (pip, cargo, dotnet).
    Line(String),
}

/// The samply release asset for this machine, when there is one (none for
/// Windows on Arm as of samply 0.13.1: it is built with cargo there).
fn prebuilt_target() -> Option<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some(("x86_64-pc-windows-msvc", "zip")),
        ("linux", "x86_64") => Some(("x86_64-unknown-linux-gnu", "tar.xz")),
        ("linux", "aarch64") => Some(("aarch64-unknown-linux-gnu", "tar.xz")),
        ("macos", "x86_64") => Some(("x86_64-apple-darwin", "tar.xz")),
        ("macos", "aarch64") => Some(("aarch64-apple-darwin", "tar.xz")),
        _ => None,
    }
}

/// Why samply can't be installed where it has no build and cargo is missing.
const SAMPLY_NEEDS_CARGO: &str =
    "samply publishes no build for this machine and is built with cargo, which isn't installed (https://rustup.rs)";

fn python() -> Option<PathBuf> {
    ["python3", "python", "py"].into_iter().find_map(|name| {
        let path = dove_os::paths::find_program(name)?;
        // The Microsoft Store stub is not Python.
        let stub = path.to_string_lossy().to_ascii_lowercase().contains("windowsapps");
        (!stub).then_some(path)
    })
}

/// Install `tool`, reporting progress; stops early when `cancel` is set.
/// Returns where it is now. Blocking: run on a background thread.
pub fn install(tool: Tool, progress: &dyn Fn(Progress), cancel: &AtomicBool) -> Result<PathBuf, String> {
    match tool {
        Tool::Samply => match prebuilt_target() {
            Some((target, ext)) => install_samply_release(target, ext, progress, cancel)?,
            None => {
                let cargo = dove_os::paths::find_program("cargo").ok_or(SAMPLY_NEEDS_CARGO)?;
                run_installer(&cargo, &["install", "--locked", "samply"], progress, cancel)?;
            }
        },
        Tool::PySpy => {
            let python = python().ok_or("py-spy needs Python with pip to install")?;
            let mut args = vec!["-m", "pip", "install", "--user", "py-spy"];
            if python.file_stem().is_some_and(|stem| stem == "py") {
                args.insert(0, "-3");
            }
            run_installer(&python, &args, progress, cancel)?;
        }
        Tool::DotnetTrace => {
            let dotnet = dove_os::paths::find_program("dotnet").ok_or("dotnet-trace needs the .NET SDK to install")?;
            run_installer(&dotnet, &["tool", "install", "--global", "dotnet-trace"], progress, cancel)?;
        }
        Tool::Go => return Err("Install Go from https://go.dev/dl/".into()),
        Tool::Xperf => install_xperf(progress, cancel)?,
    }
    tool.find().ok_or_else(|| format!("{} was installed but cannot be found", tool.name()))
}

fn install_samply_release(target: &str, ext: &str, progress: &dyn Fn(Progress), cancel: &AtomicBool) -> Result<(), String> {
    let base = "https://github.com/mstange/samply/releases/latest/download";
    let asset = format!("samply-{target}.{ext}");
    let dir = tools_dir().join("samply");
    std::fs::create_dir_all(&dir).map_err(|err| format!("Creating {}: {err}", dir.display()))?;
    let archive = dir.join(&asset);

    let agent = agent();
    let expected = agent
        .get(&format!("{base}/{asset}.sha256"))
        .call()
        .map_err(|err| format!("Fetching samply's checksum: {err}"))?
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("Reading samply's checksum: {err}"))?;
    let expected = expected.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    download_verified(&agent, &format!("{base}/{asset}"), &expected, &archive, "samply", progress, cancel)?;

    // Windows' tar (bsdtar) reads zip archives too.
    progress(Progress::Line(format!("Unpacking {asset}")));
    let args: Vec<String> = vec![
        if ext == "zip" { "-xf".into() } else { "-xJf".into() },
        archive.to_string_lossy().into_owned(),
        "-C".into(),
        dir.to_string_lossy().into_owned(),
    ];
    let mut command = Command::new("tar");
    command.args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    dove_os::spawn::quiet(&mut command);
    let output = command.output().map_err(|err| format!("Running tar: {err}"))?;
    let _ = std::fs::remove_file(&archive);
    if !output.status.success() {
        return Err(format!("Unpacking samply failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    // The tar.xz archives hold a folder; put the binary where `find` looks.
    let exe = dove_os::paths::exe("samply");
    let wanted = dir.join(&exe);
    if !wanted.is_file() {
        let nested = std::fs::read_dir(&dir)
            .map_err(|err| err.to_string())?
            .flatten()
            .map(|entry| entry.path().join(&exe))
            .find(|path| path.is_file())
            .ok_or("The samply archive has no samply binary")?;
        std::fs::rename(&nested, &wanted).map_err(|err| format!("Moving samply: {err}"))?;
    }
    dove_os::paths::make_executable(&wanted, None).map_err(|err| format!("Making samply executable: {err}"))?;
    Ok(())
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into()
}

/// Download `url` to `path`, reporting progress, and check that its SHA-256
/// is `expected`; the file is removed when it is not (or on cancel).
fn download_verified(
    agent: &ureq::Agent,
    url: &str,
    expected: &str,
    path: &Path,
    what: &str,
    progress: &dyn Fn(Progress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut response = agent.get(url).call().map_err(|err| format!("Downloading {what}: {err}"))?;
    let total = response.body().content_length();
    let mut reader = response.body_mut().as_reader();
    let mut file = File::create(path).map_err(|err| format!("Creating {}: {err}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::SeqCst) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return Err("Cancelled".into());
        }
        let read = reader.read(&mut buffer).map_err(|err| format!("Downloading {what}: {err}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read]).map_err(|err| format!("Writing {}: {err}", path.display()))?;
        done += read as u64;
        progress(Progress::Download { done, total });
    }
    drop(file);
    let actual: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    if actual != expected {
        let _ = std::fs::remove_file(path);
        return Err(format!("{what}'s download did not match its checksum ({actual} ≠ {expected})"));
    }
    Ok(())
}

/// Unpack the Windows Performance Toolkit's command-line tools into
/// [`crate::etw::own_xperf_dir`]: an administrative install of the MSI,
/// which copies its files without installing anything.
fn install_xperf(progress: &dyn Fn(Progress), cancel: &AtomicBool) -> Result<(), String> {
    let (url, sha256) = XPERF_MSI.ok_or(XPERF_UNSUPPORTED)?;
    let dir = crate::etw::own_xperf_dir();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|err| format!("Creating {}: {err}", dir.display()))?;
    // Outside `dir`: msiexec copies the package into the folder it unpacks to.
    let msi = tools_dir().join("xperf-download.msi");
    download_verified(&agent(), url, sha256, &msi, "xperf", progress, cancel)?;

    progress(Progress::Line("Unpacking the Windows Performance Toolkit".into()));
    let mut command = Command::new("msiexec");
    command.arg("/a").arg(&msi).arg("/qn");
    // msiexec reads `PROPERTY="value"`, quoted only around the value.
    dove_os::spawn::raw_arg(&mut command, format!("TARGETDIR=\"{}\"", dir.display()));
    dove_os::spawn::quiet(&mut command);
    let status = command.stdin(Stdio::null()).status().map_err(|err| format!("Running msiexec: {err}"));
    let _ = std::fs::remove_file(&msi);
    let status = status?;
    if !status.success() {
        let code = status.code().unwrap_or(-1);
        let reason = match code {
            1618 => "another installation is running; let it finish and record again",
            1619 | 1620 => "the downloaded package could not be opened",
            _ => "msiexec could not unpack the package",
        };
        return Err(format!("Unpacking xperf failed ({reason}; msiexec exit code {code})"));
    }
    // The package's copy in the unpacked folder is not needed.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("msi")) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    if crate::etw::own_xperf().is_file() { Ok(()) } else { Err("The Windows Performance Toolkit package had no xperf.exe".into()) }
}

/// Run an installer to the end, forwarding its output.
fn run_installer(program: &Path, args: &[&str], progress: &dyn Fn(Progress), cancel: &AtomicBool) -> Result<(), String> {
    progress(Progress::Line(format!("{} {}", program.file_stem().unwrap_or_default().to_string_lossy(), args.join(" "))));
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // A group of its own, so cancelling reaches what it starts.
    dove_os::spawn::own_group(dove_os::spawn::quiet(&mut command));
    let mut child = command.spawn().map_err(|err| format!("Running {}: {err}", program.display()))?;
    let (sender, lines) = std::sync::mpsc::channel();
    let readers = [
        child.stdout.take().map(|out| dove_build::read_lines(out, sender.clone())),
        child.stderr.take().map(|err| dove_build::read_lines(err, sender.clone())),
    ];
    drop(sender);
    let mut tail = Vec::new();
    loop {
        match lines.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                if tail.len() == 8 {
                    tail.remove(0);
                }
                tail.push(line.clone());
                progress(Progress::Line(line));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if cancel.load(Ordering::SeqCst) {
            dove_os::process::kill_tree(child.id());
            let _ = child.wait();
            return Err("Cancelled".into());
        }
    }
    for reader in readers.into_iter().flatten() {
        let _ = reader.join();
    }
    let status = child.wait().map_err(|err| err.to_string())?;
    if status.success() { Ok(()) } else { Err(format!("{} failed: {}", program.display(), tail.join("\n"))) }
}
