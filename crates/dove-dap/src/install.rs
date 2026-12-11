//! Installing a missing adapter when the user asks to: Delve with
//! `go install`, debugpy with pip into dove's adapters folder, and js-debug,
//! CodeLLDB and netcoredbg from their latest GitHub release, downloaded and
//! unpacked into `<adapters>/<id>`.
//!
//! Everything is blocking and reports [`Progress`] as it goes; a raised
//! cancel flag stops the download or kills the tool within ~100ms and leaves
//! nothing half-installed behind.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::Value;

use crate::adapter::{self, AdapterCommand, AdapterId, Env};

/// How far an install is.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    /// What is happening: "Downloading codelldb-win32-x64.vsix (12.3 of
    /// 45.6 MB)", or a line of `go install`'s or pip's output.
    pub message: String,
    /// Done so far, 0 to 1, when it is known.
    pub fraction: Option<f32>,
}

/// How often download progress is reported.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// How often a running tool is checked for cancellation.
const POLL: Duration = Duration::from_millis(100);

const DELVE_PACKAGE: &str = "github.com/go-delve/delve/cmd/dlv@latest";

/// Whether dove can install `id` on this machine. lldb-dap comes with LLVM,
/// so it isn't; CodeLLDB is the native adapter dove installs. netcoredbg
/// publishes no Windows on Arm build.
pub fn installable(id: AdapterId) -> bool {
    installable_on(id, std::env::consts::OS, std::env::consts::ARCH)
}

/// [`installable`] on a platform (`std::env::consts::OS` and `ARCH`
/// spellings).
fn installable_on(id: AdapterId, os: &str, arch: &str) -> bool {
    match id {
        AdapterId::LldbDap => false,
        AdapterId::CodeLldb | AdapterId::Netcoredbg => asset_name(id, os, arch).is_some(),
        AdapterId::Delve | AdapterId::Debugpy | AdapterId::JsDebug => true,
    }
}

/// What installing `id` will do, for the UI to show before the user agrees.
pub fn describe(id: AdapterId) -> String {
    let into = |id: AdapterId| {
        adapter::adapters_dir()
            .map(|dir| dir.join(id.dir_name()).display().to_string())
            .unwrap_or_else(|| format!("dove's data folder ({})", id.dir_name()))
    };
    match id {
        AdapterId::LldbDap => {
            "lldb-dap comes with LLVM: install LLVM (https://github.com/llvm/llvm-project/releases) and put its bin folder on PATH"
                .to_owned()
        }
        AdapterId::Delve => format!("go install {DELVE_PACKAGE}"),
        AdapterId::Debugpy => format!("python -m pip install --upgrade --target {} debugpy", into(id)),
        AdapterId::JsDebug | AdapterId::CodeLldb | AdapterId::Netcoredbg => {
            let asset = match id {
                AdapterId::JsDebug => Some("js-debug-dap".to_owned()),
                _ => asset_name(id, std::env::consts::OS, std::env::consts::ARCH),
            };
            match asset {
                Some(asset) => format!("Download {asset} from the latest github.com/{} release into {}", repo(id), into(id)),
                None => format!(
                    "{} publishes no build for {} {}, so dove can't install it",
                    id.label(),
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ),
            }
        }
    }
}

/// Install `id` (blocking), reporting progress, and find it afterwards.
/// Only called once the user asked for it.
pub fn install(id: AdapterId, on_progress: &mut dyn FnMut(Progress), cancel: &AtomicBool) -> Result<AdapterCommand> {
    let env = Env::current();
    let adapters = env.adapters.clone().ok_or_else(|| anyhow!("there's no local data folder to install into"))?;
    match id {
        AdapterId::LldbDap => bail!("{}", describe(id)),
        AdapterId::Delve => {
            let go = env.which("go").ok_or_else(|| anyhow!("Delve is installed with Go: install Go (https://go.dev/dl) and try again"))?;
            on_progress(Progress { message: format!("go install {DELVE_PACKAGE}"), fraction: None });
            let mut command = Command::new(go);
            command.args(["install", DELVE_PACKAGE]);
            run(command, on_progress, cancel)?;
        }
        AdapterId::Debugpy => {
            let python = adapter::find_python(&env)
                .ok_or_else(|| anyhow!("debugpy needs Python 3: install it (https://www.python.org/downloads) and try again"))?;
            install_into(&adapters, id, cancel, |staging| {
                on_progress(Progress { message: "pip install debugpy".to_owned(), fraction: None });
                let mut command = Command::new(&python);
                command
                    .args(["-m", "pip", "install", "--upgrade", "--disable-pip-version-check", "--no-input", "--target"])
                    .arg(staging)
                    .arg("debugpy");
                run(command, on_progress, cancel)
            })?;
        }
        AdapterId::JsDebug | AdapterId::CodeLldb | AdapterId::Netcoredbg => {
            if id == AdapterId::JsDebug && env.which("node").is_none() {
                bail!("js-debug runs on Node.js: install it (https://nodejs.org) and try again");
            }
            install_release(&adapters, id, on_progress, cancel)?;
        }
    }
    adapter::find(id).ok_or_else(|| anyhow!("{} was installed, but dove can't find it", id.label()))
}

/// The GitHub repository `id` is released from.
fn repo(id: AdapterId) -> &'static str {
    match id {
        AdapterId::JsDebug => "microsoft/vscode-js-debug",
        AdapterId::CodeLldb => "vadimcn/codelldb",
        AdapterId::Netcoredbg => "Samsung/netcoredbg",
        AdapterId::LldbDap => "llvm/llvm-project",
        AdapterId::Delve => "go-delve/delve",
        AdapterId::Debugpy => "microsoft/debugpy",
    }
}

/// The release asset of `id` for a platform (`std::env::consts::OS` and
/// `ARCH` spellings). js-debug's is versioned, so it is matched by prefix
/// in [`pick_asset`] instead.
fn asset_name(id: AdapterId, os: &str, arch: &str) -> Option<String> {
    match id {
        AdapterId::CodeLldb => {
            let os = match os {
                "windows" => "win32",
                "linux" => "linux",
                "macos" => "darwin",
                _ => return None,
            };
            let arch = match arch {
                "x86_64" => "x64",
                "aarch64" => "arm64",
                _ => return None,
            };
            Some(format!("codelldb-{os}-{arch}.vsix"))
        }
        AdapterId::Netcoredbg => Some(
            match (os, arch) {
                ("windows", "x86_64") => "netcoredbg-win64.zip",
                ("linux", "x86_64") => "netcoredbg-linux-amd64.tar.gz",
                ("linux", "aarch64") => "netcoredbg-linux-arm64.tar.gz",
                ("macos", "x86_64") => "netcoredbg-osx-amd64.tar.gz",
                ("macos", "aarch64") => "netcoredbg-osx-arm64.zip",
                _ => return None,
            }
            .to_owned(),
        ),
        _ => None,
    }
}

/// A file attached to a GitHub release.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Asset {
    name: String,
    url: String,
    size: Option<u64>,
}

/// The asset of `release` (GitHub's `releases/latest` JSON) to install `id`
/// from on a platform.
fn pick_asset(id: AdapterId, release: &Value, os: &str, arch: &str) -> Result<Asset> {
    let wanted = asset_name(id, os, arch);
    let matches = |name: &str| match id {
        AdapterId::JsDebug => name.starts_with("js-debug-dap-") && name.ends_with(".tar.gz"),
        _ => wanted.as_deref() == Some(name),
    };
    if id != AdapterId::JsDebug && wanted.is_none() {
        bail!("{} publishes no build for {os} {arch}", id.label());
    }
    let tag = release.get("tag_name").and_then(Value::as_str).unwrap_or("the latest release");
    release
        .get("assets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|asset| {
            let name = asset.get("name")?.as_str()?;
            if !matches(name) {
                return None;
            }
            Some(Asset {
                name: name.to_owned(),
                url: asset.get("browser_download_url")?.as_str()?.to_owned(),
                size: asset.get("size").and_then(Value::as_u64),
            })
        })
        .ok_or_else(|| anyhow!("{} {tag} has no {}", id.label(), wanted.as_deref().unwrap_or("js-debug-dap archive")))
}

fn install_release(adapters: &Path, id: AdapterId, on_progress: &mut dyn FnMut(Progress), cancel: &AtomicBool) -> Result<()> {
    on_progress(Progress { message: format!("Looking up the latest {} release", id.label()), fraction: None });
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo(id));
    let text = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .new_agent()
        .get(&url)
        .header("User-Agent", "dove")
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("requesting {url}"))?
        .body_mut()
        .read_to_string()
        .with_context(|| format!("reading {url}"))?;
    let release: Value = serde_json::from_str(&text).with_context(|| format!("parsing {url}"))?;
    let asset = pick_asset(id, &release, std::env::consts::OS, std::env::consts::ARCH)?;
    if cancel.load(Ordering::SeqCst) {
        bail!("cancelled");
    }

    fs::create_dir_all(adapters).with_context(|| format!("creating {}", adapters.display()))?;
    let archive = adapters.join(format!("{}.download", id.dir_name()));
    let result = install_into(adapters, id, cancel, |staging| {
        download(&asset, &archive, on_progress, cancel)?;
        on_progress(Progress { message: format!("Unpacking {}", asset.name), fraction: None });
        let file = File::open(&archive).with_context(|| format!("opening {}", archive.display()))?;
        if asset.name.ends_with(".tar.gz") || asset.name.ends_with(".tgz") {
            untar(BoundedReader::new(flate2::read::GzDecoder::new(file), MAX_ARCHIVE_BYTES), staging, cancel)
        } else {
            unzip(file, staging, cancel)
        }
    });
    let _ = fs::remove_file(&archive);
    result
}

/// Fill `<adapters>/<id>.partial` with `fill`, then swap it in for
/// `<adapters>/<id>`. On failure (or cancellation) the partial folder is
/// removed and any earlier install stays.
fn install_into(adapters: &Path, id: AdapterId, cancel: &AtomicBool, fill: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let staging = adapters.join(format!("{}.partial", id.dir_name()));
    let target = adapters.join(id.dir_name());
    if staging.exists() {
        fs::remove_dir_all(&staging).with_context(|| format!("removing {}", staging.display()))?;
    }
    fs::create_dir_all(&staging).with_context(|| format!("creating {}", staging.display()))?;
    let result = fill(&staging).and_then(|()| {
        if cancel.load(Ordering::SeqCst) {
            bail!("cancelled");
        }
        if target.exists() {
            fs::remove_dir_all(&target)
                .with_context(|| format!("removing the earlier install at {} (is a debug session using it?)", target.display()))?;
        }
        fs::rename(&staging, &target).with_context(|| format!("moving the install into {}", target.display()))
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

/// Download `asset` to `dest` a chunk at a time, reporting the fraction
/// done and stopping when cancelled.
fn download(asset: &Asset, dest: &Path, on_progress: &mut dyn FnMut(Progress), cancel: &AtomicBool) -> Result<()> {
    // Archives can be large: connecting, the response headers and each read
    // are bounded instead of the whole transfer.
    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .new_agent();
    let mut response = agent.get(&asset.url).header("User-Agent", "dove").call().with_context(|| format!("requesting {}", asset.url))?;
    let total = response.body().content_length().or(asset.size).filter(|&total| total > 0);
    if let Some(declared) = total
        && declared > MAX_ARCHIVE_BYTES
    {
        bail!("{} is {} bytes (limit is {MAX_ARCHIVE_BYTES} bytes)", asset.name, declared);
    }
    let mut reader = response.body_mut().as_reader();
    let mut file = File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    let mut reported: Option<Instant> = None;
    loop {
        if cancel.load(Ordering::SeqCst) {
            bail!("cancelled");
        }
        let read = reader.read(&mut buffer).with_context(|| format!("downloading {}", asset.url))?;
        if read == 0 {
            break;
        }
        done = done.saturating_add(read as u64);
        if done > MAX_ARCHIVE_BYTES {
            bail!("download of {} exceeds maximum size ({MAX_ARCHIVE_BYTES} bytes)", asset.name);
        }
        file.write_all(&buffer[..read])?;
        if reported.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL) {
            reported = Some(Instant::now());
            on_progress(download_progress(&asset.name, done, total));
        }
    }
    file.flush()?;
    on_progress(download_progress(&asset.name, done, total));
    Ok(())
}

fn download_progress(name: &str, done: u64, total: Option<u64>) -> Progress {
    let mb = |bytes: u64| bytes as f64 / 1_000_000.0;
    match total {
        Some(total) => Progress {
            message: format!("Downloading {name} ({:.1} of {:.1} MB)", mb(done), mb(total)),
            fraction: Some((done as f64 / total as f64).min(1.0) as f32),
        },
        None => Progress { message: format!("Downloading {name} ({:.1} MB)", mb(done)), fraction: None },
    }
}

/// Run a tool without a console window, its output lines as progress; kill
/// it (and what it started) when cancelled.
fn run(mut command: Command, on_progress: &mut dyn FnMut(Progress), cancel: &AtomicBool) -> Result<()> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Its own process group, so cancelling reaches what it started.
    dove_os::spawn::own_group(dove_os::spawn::quiet(&mut command));
    let display = format!(
        "{} {}",
        Path::new(command.get_program()).file_stem().unwrap_or_default().to_string_lossy(),
        command.get_args().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>().join(" ")
    );
    let mut child = command.spawn().with_context(|| format!("starting {display}"))?;
    let (lines, received) = mpsc::channel();
    let readers = [
        child.stdout.take().map(|out| dove_build::read_lines(out, lines.clone())),
        child.stderr.take().map(|err| dove_build::read_lines(err, lines.clone())),
    ];
    drop(lines);
    let mut last = Vec::new();
    loop {
        if cancel.load(Ordering::SeqCst) {
            dove_os::process::kill_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            bail!("cancelled");
        }
        match received.recv_timeout(POLL) {
            Ok(line) => {
                if line.trim().is_empty() {
                    continue;
                }
                if last.len() == 8 {
                    last.remove(0);
                }
                last.push(line.clone());
                on_progress(Progress { message: line, fraction: None });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    for reader in readers.into_iter().flatten() {
        let _ = reader.join();
    }
    let status = child.wait().with_context(|| format!("waiting for {display}"))?;
    if !status.success() {
        bail!("{display} failed ({status}):\n{}", last.join("\n"));
    }
    Ok(())
}

/// `root` joined with archive member `name`, split on `/` and `\`. `None`
/// for absolute names, drive or stream syntax (`:`), `..`, or nothing left.
fn safe_join(root: &Path, name: &str) -> Option<PathBuf> {
    if name.starts_with(['/', '\\']) {
        return None;
    }
    let mut path = root.to_path_buf();
    let mut any = false;
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            part if part.contains(':') => return None,
            part => {
                path.push(part);
                any = true;
            }
        }
    }
    any.then_some(path)
}

/// Maximum entries extracted from a single adapter archive (zip/tar bomb cap).
const MAX_ARCHIVE_ENTRIES: usize = 10_000;
/// Maximum total uncompressed bytes extracted from a single adapter archive (512 MiB).
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// A `Read` wrapper that stops decompression once more than `limit` bytes have
/// been produced, preventing gzip/tar bombs from exhausting CPU or memory even
/// through skipped entries or oversized PAX headers.
struct BoundedReader<R> {
    inner: R,
    remaining: u64,
    limit: u64,
}

impl<R> BoundedReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self { inner, remaining: limit, limit }
    }
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut probe = [0u8; 1];
            if self.inner.read(&mut probe)? == 0 {
                return Ok(0);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive exceeds maximum decompressed size ({} bytes)", self.limit),
            ));
        }
        let cap = (buf.len() as u64).min(self.remaining) as usize;
        let read = self.inner.read(&mut buf[..cap])?;
        self.remaining -= read as u64;
        Ok(read)
    }
}

/// Extract a zip (or `.vsix`) into `dest`, refusing any member that would
/// land outside it or exceed archive-bomb entry/byte caps. Links are skipped.
fn unzip(file: File, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut zip = zip::ZipArchive::new(file).context("reading zip archive")?;
    if zip.len() > MAX_ARCHIVE_ENTRIES {
        bail!("archive has {} entries (limit is {MAX_ARCHIVE_ENTRIES})", zip.len());
    }
    let mut total_bytes: u64 = 0;
    for i in 0..zip.len() {
        if cancel.load(Ordering::SeqCst) {
            bail!("cancelled");
        }
        let member = zip.by_index(i)?;
        let name = member.name().to_owned();
        let out = safe_join(dest, &name).ok_or_else(|| anyhow!("unsafe path in archive: {name:?}"))?;
        if member.is_symlink() {
            log::debug!("skipping symlink {name:?} in archive");
            continue;
        }
        if member.is_dir() {
            fs::create_dir_all(&out)?;
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        let mode = member.unix_mode();
        let remaining = MAX_ARCHIVE_BYTES.saturating_sub(total_bytes);
        let mut file = File::create(&out).with_context(|| format!("creating {}", out.display()))?;
        let written = io::copy(&mut member.take(remaining.saturating_add(1)), &mut file)?;
        total_bytes = total_bytes.saturating_add(written);
        if total_bytes > MAX_ARCHIVE_BYTES {
            bail!("archive exceeds maximum extracted size ({MAX_ARCHIVE_BYTES} bytes)");
        }
        drop(file);
        dove_os::paths::make_executable(&out, mode)?;
    }
    Ok(())
}

/// Extract a tar stream into `dest`, refusing any entry that would land
/// outside it or exceed archive-bomb entry/byte caps. Links and special files are skipped.
fn untar(reader: impl Read, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    untar_with_limits(reader, dest, cancel, MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_BYTES)
}

fn untar_with_limits(reader: impl Read, dest: &Path, cancel: &AtomicBool, max_entries: usize, max_bytes: u64) -> Result<()> {
    // Bound total decompressed bytes on the stream itself so skipped entries
    // and oversized headers cannot decompress unboundedly.
    let mut tar = tar::Archive::new(BoundedReader::new(reader, max_bytes));
    let mut entries_seen: usize = 0;
    let mut total_bytes: u64 = 0;
    for entry in tar.entries().context("reading tar archive")? {
        if cancel.load(Ordering::SeqCst) {
            bail!("cancelled");
        }
        entries_seen += 1;
        if entries_seen > max_entries {
            bail!("archive exceeds maximum entry count ({max_entries})");
        }
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let out = safe_join(dest, &name).ok_or_else(|| anyhow!("unsafe path in archive: {name:?}"))?;
        if kind.is_dir() {
            fs::create_dir_all(&out)?;
        } else if kind.is_file() || kind == tar::EntryType::Continuous {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            let remaining = max_bytes.saturating_sub(total_bytes);
            let mode = entry.header().mode().ok();
            let mut file = File::create(&out).with_context(|| format!("creating {}", out.display()))?;
            let written = io::copy(&mut (&mut entry).take(remaining.saturating_add(1)), &mut file)?;
            total_bytes = total_bytes.saturating_add(written);
            if total_bytes > max_bytes {
                bail!("archive exceeds maximum extracted size ({max_bytes} bytes)");
            }
            drop(file);
            dove_os::paths::make_executable(&out, mode)?;
        } else {
            log::debug!("skipping {kind:?} entry {name:?} in archive");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from GitHub's `releases/latest` replies.
    const CODELLDB: &str = r#"{
      "tag_name": "v1.11.8",
      "assets": [
        {"name": "codelldb-darwin-arm64.vsix", "size": 40000000, "browser_download_url": "https://github.com/vadimcn/codelldb/releases/download/v1.11.8/codelldb-darwin-arm64.vsix"},
        {"name": "codelldb-darwin-x64.vsix", "size": 41000000, "browser_download_url": "https://github.com/vadimcn/codelldb/releases/download/v1.11.8/codelldb-darwin-x64.vsix"},
        {"name": "codelldb-linux-arm64.vsix", "size": 42000000, "browser_download_url": "https://github.com/vadimcn/codelldb/releases/download/v1.11.8/codelldb-linux-arm64.vsix"},
        {"name": "codelldb-linux-armhf.vsix", "size": 43000000, "browser_download_url": "https://github.com/vadimcn/codelldb/releases/download/v1.11.8/codelldb-linux-armhf.vsix"},
        {"name": "codelldb-linux-x64.vsix", "size": 44000000, "browser_download_url": "https://github.com/vadimcn/codelldb/releases/download/v1.11.8/codelldb-linux-x64.vsix"},
        {"name": "codelldb-win32-arm64.vsix", "size": 45000000, "browser_download_url": "https://github.com/vadimcn/codelldb/releases/download/v1.11.8/codelldb-win32-arm64.vsix"},
        {"name": "codelldb-win32-x64.vsix", "size": 46000000, "browser_download_url": "https://github.com/vadimcn/codelldb/releases/download/v1.11.8/codelldb-win32-x64.vsix"}
      ]
    }"#;

    const NETCOREDBG: &str = r#"{
      "tag_name": "3.1.2-1054",
      "assets": [
        {"name": "netcoredbg-linux-amd64.tar.gz", "size": 1, "browser_download_url": "https://example.test/netcoredbg-linux-amd64.tar.gz"},
        {"name": "netcoredbg-linux-arm64.tar.gz", "size": 2, "browser_download_url": "https://example.test/netcoredbg-linux-arm64.tar.gz"},
        {"name": "netcoredbg-osx-amd64.tar.gz", "size": 3, "browser_download_url": "https://example.test/netcoredbg-osx-amd64.tar.gz"},
        {"name": "netcoredbg-osx-arm64.zip", "size": 5, "browser_download_url": "https://example.test/netcoredbg-osx-arm64.zip"},
        {"name": "netcoredbg-win64.zip", "size": 4, "browser_download_url": "https://example.test/netcoredbg-win64.zip"}
      ]
    }"#;

    const JS_DEBUG: &str = r#"{
      "tag_name": "v1.105.0",
      "assets": [
        {"name": "js-debug-companion.vsix", "size": 1, "browser_download_url": "https://example.test/companion.vsix"},
        {"name": "js-debug-dap-v1.105.0.tar.gz", "size": 2, "browser_download_url": "https://example.test/js-debug-dap-v1.105.0.tar.gz"},
        {"name": "js-debug.vsix", "size": 3, "browser_download_url": "https://example.test/js-debug.vsix"}
      ]
    }"#;

    fn pick(id: AdapterId, json: &str, os: &str, arch: &str) -> Result<Asset> {
        pick_asset(id, &serde_json::from_str(json).unwrap(), os, arch)
    }

    #[test]
    fn picks_the_platform_asset() {
        for (os, arch, name) in [
            ("windows", "x86_64", "codelldb-win32-x64.vsix"),
            ("windows", "aarch64", "codelldb-win32-arm64.vsix"),
            ("linux", "x86_64", "codelldb-linux-x64.vsix"),
            ("linux", "aarch64", "codelldb-linux-arm64.vsix"),
            ("macos", "x86_64", "codelldb-darwin-x64.vsix"),
            ("macos", "aarch64", "codelldb-darwin-arm64.vsix"),
        ] {
            let asset = pick(AdapterId::CodeLldb, CODELLDB, os, arch).unwrap();
            assert_eq!(asset.name, name);
            assert!(asset.url.ends_with(name));
        }
        assert_eq!(pick(AdapterId::CodeLldb, CODELLDB, "windows", "x86_64").unwrap().size, Some(46000000));

        for (os, arch, name) in [
            ("windows", "x86_64", "netcoredbg-win64.zip"),
            ("linux", "x86_64", "netcoredbg-linux-amd64.tar.gz"),
            ("linux", "aarch64", "netcoredbg-linux-arm64.tar.gz"),
            ("macos", "x86_64", "netcoredbg-osx-amd64.tar.gz"),
            ("macos", "aarch64", "netcoredbg-osx-arm64.zip"),
        ] {
            assert_eq!(pick(AdapterId::Netcoredbg, NETCOREDBG, os, arch).unwrap().name, name);
        }
        let err = pick(AdapterId::Netcoredbg, NETCOREDBG, "windows", "aarch64").unwrap_err();
        assert!(err.to_string().contains("no build"), "{err}");

        let asset = pick(AdapterId::JsDebug, JS_DEBUG, "linux", "x86_64").unwrap();
        assert_eq!(asset.name, "js-debug-dap-v1.105.0.tar.gz");

        let err = pick(AdapterId::CodeLldb, r#"{"tag_name": "v2", "assets": []}"#, "linux", "x86_64").unwrap_err();
        assert!(err.to_string().contains("v2 has no codelldb-linux-x64.vsix"), "{err}");
    }

    #[test]
    fn describes_installs() {
        assert!(!installable(AdapterId::LldbDap));
        for (os, arch) in [("windows", "x86_64"), ("linux", "x86_64"), ("linux", "aarch64"), ("macos", "x86_64"), ("macos", "aarch64")] {
            assert!(AdapterId::ALL.iter().filter(|&&id| id != AdapterId::LldbDap).all(|&id| installable_on(id, os, arch)), "{os} {arch}");
        }
        // netcoredbg publishes no Windows on Arm build; CodeLLDB does.
        assert!(!installable_on(AdapterId::Netcoredbg, "windows", "aarch64"));
        assert!(installable_on(AdapterId::CodeLldb, "windows", "aarch64"));
        assert_eq!(describe(AdapterId::Delve), "go install github.com/go-delve/delve/cmd/dlv@latest");
        assert!(describe(AdapterId::Debugpy).contains("pip install"));
        assert!(describe(AdapterId::LldbDap).contains("LLVM"));
    }

    #[test]
    fn safe_join_rejects_escapes() {
        let root = Path::new("root");
        assert_eq!(safe_join(root, "./a/b\\c.exe"), Some(root.join("a").join("b").join("c.exe")));
        assert_eq!(safe_join(root, "../evil"), None);
        assert_eq!(safe_join(root, "a/../../evil"), None);
        assert_eq!(safe_join(root, "/etc/passwd"), None);
        assert_eq!(safe_join(root, "C:/Windows"), None);
        assert_eq!(safe_join(root, "./"), None);
    }

    fn zip_bytes(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (name, data) in members {
            writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    /// A gzipped tar whose header names are written raw, so `..` gets in.
    fn tar_gz(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (name, data) in members {
            let mut header = tar::Header::new_gnu();
            let bytes = name.as_bytes();
            header.as_old_mut().name[..bytes.len()].copy_from_slice(bytes);
            header.set_size(data.len() as u64);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append(&header, *data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extracts_archives() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);

        let vsix = dir.path().join("codelldb.vsix");
        fs::write(&vsix, zip_bytes(&[("extension.vsixmanifest", b"<x/>"), ("extension/adapter/codelldb.exe", b"MZ")])).unwrap();
        let out = dir.path().join("zip");
        unzip(File::open(&vsix).unwrap(), &out, &cancel).unwrap();
        assert_eq!(fs::read(out.join("extension").join("adapter").join("codelldb.exe")).unwrap(), b"MZ");

        let archive = dir.path().join("js.tar.gz");
        fs::write(&archive, tar_gz(&[("js-debug/src/dapDebugServer.js", b"// js")])).unwrap();
        let out = dir.path().join("tar");
        untar(flate2::read::GzDecoder::new(File::open(&archive).unwrap()), &out, &cancel).unwrap();
        assert_eq!(fs::read(out.join("js-debug").join("src").join("dapDebugServer.js")).unwrap(), b"// js");
    }

    #[test]
    fn extraction_refuses_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let out = dir.path().join("out");

        let archive = dir.path().join("evil.zip");
        fs::write(&archive, zip_bytes(&[("ok.txt", b"ok"), ("../evil.txt", b"evil")])).unwrap();
        let err = unzip(File::open(&archive).unwrap(), &out, &cancel).unwrap_err();
        assert!(err.to_string().contains("unsafe path"), "{err}");
        assert!(!dir.path().join("evil.txt").exists());

        let archive = dir.path().join("evil.tar.gz");
        fs::write(&archive, tar_gz(&[("../evil.txt", b"evil")])).unwrap();
        let err = untar(flate2::read::GzDecoder::new(File::open(&archive).unwrap()), &out, &cancel).unwrap_err();
        assert!(err.to_string().contains("unsafe path"), "{err}");
        assert!(!dir.path().join("evil.txt").exists());
    }

    #[test]
    fn a_failed_install_keeps_the_earlier_one() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let earlier = dir.path().join("netcoredbg").join("old.txt");
        fs::create_dir_all(earlier.parent().unwrap()).unwrap();
        fs::write(&earlier, b"old").unwrap();

        let err = install_into(dir.path(), AdapterId::Netcoredbg, &cancel, |staging| {
            fs::write(staging.join("half.txt"), b"half")?;
            bail!("network down")
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "network down");
        assert!(earlier.is_file());
        assert!(!dir.path().join("netcoredbg.partial").exists());

        // Cancelled once filled: still nothing swapped in.
        cancel.store(true, Ordering::SeqCst);
        assert!(install_into(dir.path(), AdapterId::Netcoredbg, &cancel, |_| Ok(())).is_err());
        assert!(earlier.is_file());
        cancel.store(false, Ordering::SeqCst);

        install_into(dir.path(), AdapterId::Netcoredbg, &cancel, |staging| Ok(fs::write(staging.join("new.txt"), b"new")?)).unwrap();
        assert!(!earlier.exists());
        assert!(dir.path().join("netcoredbg").join("new.txt").is_file());
        assert!(!dir.path().join("netcoredbg.partial").exists());
    }

    #[test]
    fn cancelling_kills_the_tool() {
        let cancel = AtomicBool::new(false);
        let mut command =
            dove_os::spawn::shell_line(if cfg!(windows) { "echo started && ping -n 30 127.0.0.1" } else { "echo started; sleep 30" });
        command.current_dir(std::env::temp_dir());
        let started = Instant::now();
        let mut lines = Vec::new();
        let err = run(
            command,
            &mut |progress| {
                lines.push(progress.message);
                cancel.store(true, Ordering::SeqCst);
            },
            &cancel,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "cancelled");
        assert_eq!(lines.first().map(|line| line.trim()), Some("started"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn untar_enforces_entry_and_decompressed_byte_caps() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);

        // Exceeding the entry count fails cleanly.
        let mut raw_entries = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut raw_entries);
            for i in 0..3 {
                let data = b"ok";
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_cksum();
                builder.append_data(&mut header, format!("f{i}.txt"), &data[..]).unwrap();
            }
            builder.finish().unwrap();
        }
        assert!(untar_with_limits(&raw_entries[..], dir.path(), &cancel, 2, 1024 * 1024).is_err());

        // Exceeding the total decompressed stream cap fails even before extracting large bodies.
        let mut raw_big = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut raw_big);
            let payload = vec![b'x'; 4096];
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_cksum();
            builder.append_data(&mut header, "big.bin", &payload[..]).unwrap();
            builder.finish().unwrap();
        }
        let err = untar_with_limits(&raw_big[..], dir.path(), &cancel, 10, 1024).unwrap_err().to_string();
        assert!(err.contains("decompressed") || err.contains("extracted"), "{err}");
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig { cases: 128, failure_persistence: None, ..proptest::prelude::ProptestConfig::default() })]

        #[test]
        fn safe_join_never_escapes_root_for_arbitrary_segments(
            parts in proptest::collection::vec(
                proptest::prop_oneof![
                    proptest::strategy::Just("..".to_owned()),
                    proptest::strategy::Just(".".to_owned()),
                    proptest::strategy::Just(String::new()),
                    proptest::strategy::Just("C:".to_owned()),
                    proptest::strategy::Just("file:stream".to_owned()),
                    "[a-zA-Z0-9._-]{1,10}",
                ],
                0..8,
            ),
            leading in proptest::prop_oneof![
                proptest::strategy::Just(""),
                proptest::strategy::Just("/"),
                proptest::strategy::Just("\\"),
            ],
            sep in proptest::prop_oneof![
                proptest::strategy::Just("/"),
                proptest::strategy::Just("\\"),
            ],
        ) {
            let root = Path::new("dove_safe_root");
            let candidate = format!("{leading}{}", parts.join(sep));
            if let Some(joined) = safe_join(root, &candidate) {
                proptest::prop_assert!(!candidate.starts_with(['/', '\\']));
                proptest::prop_assert!(joined.starts_with(root));
                proptest::prop_assert_ne!(&joined, root);
                let rel = joined.strip_prefix(root).unwrap();
                for comp in rel.components() {
                    match comp {
                        std::path::Component::Normal(seg) => {
                            let s = seg.to_string_lossy();
                            proptest::prop_assert!(!s.contains(':'));
                            proptest::prop_assert_ne!(s.as_ref(), "..");
                        }
                        other => proptest::prop_assert!(false, "unexpected component {other:?} in {joined:?}"),
                    }
                }
            }
        }

        #[test]
        fn safe_join_rejects_traversal_absolute_and_colon_paths(
            prefix in "[a-z0-9_-]{0,8}",
            suffix in "[a-z0-9_-]{1,8}",
            sep in proptest::prop_oneof![
                proptest::strategy::Just("/"),
                proptest::strategy::Just("\\"),
            ],
        ) {
            let root = Path::new("dove_safe_root");
            let traversal = if prefix.is_empty() {
                format!("..{sep}{suffix}")
            } else {
                format!("{prefix}{sep}..{sep}{suffix}")
            };
            proptest::prop_assert_eq!(safe_join(root, &traversal), None);
            proptest::prop_assert_eq!(safe_join(root, &format!("{sep}{suffix}")), None);
            proptest::prop_assert_eq!(safe_join(root, &format!("C:{sep}{suffix}")), None);
            proptest::prop_assert_eq!(safe_join(root, &format!("{suffix}:ads")), None);
        }

        #[test]
        fn safe_join_accepts_safe_relative_paths(
            segs in proptest::collection::vec("[a-zA-Z0-9_-]{1,10}", 1..6),
            sep in proptest::prop_oneof![
                proptest::strategy::Just("/"),
                proptest::strategy::Just("\\"),
            ],
        ) {
            let root = Path::new("dove_safe_root");
            let expected = segs.iter().fold(root.to_path_buf(), |acc, seg| acc.join(seg));
            proptest::prop_assert_eq!(safe_join(root, &segs.join(sep)), Some(expected));
        }
    }
}
