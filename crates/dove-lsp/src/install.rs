//! Installing a language server into dove's own folder, when the user asks
//! to: `<servers>/<name>/<version>` under `%LOCALAPPDATA%\dove\servers`, no
//! administrator rights and nothing outside that folder.
//!
//! [`plan`] works out what installing takes on this machine (Node.js first
//! for an npm package when there is no recent one), [`execute`] does it:
//! each folder is filled as `<version>.partial`, checked (a download's
//! SHA-256 before it is unpacked, an npm package's integrity against the
//! registry's, the program running for its version) and only then renamed
//! into place, with a `.dove-install.json` marking it complete. A failure or
//! a cancel leaves nothing half-installed and any earlier install as it was.

use std::{
    fmt,
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    locate::{self, Machine},
    registry::{Asset, Install, Registry, Server, Toolchain},
};

/// The file that marks an install folder complete.
pub const MARKER: &str = ".dove-install.json";
/// Where Node.js goes, under the servers folder.
pub const NODE_DIR: &str = "node";
/// npm's and Go's download caches, under the servers folder: removing the
/// servers folder removes everything dove put on the machine.
const CACHE_DIR: &str = ".cache";
/// What the UI says of a server installed as an x64 build on Windows on Arm.
pub const EMULATED: &str = "an x64 build, run under emulation";

/// How often download progress is reported.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// How often a running tool is checked for cancellation.
const POLL: Duration = Duration::from_millis(100);
/// How long an installed program may take to print its version.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(20);

/// Where dove installs servers: `%LOCALAPPDATA%\dove\servers` (on Linux
/// `~/.local/share/dove/servers`); under `DOVE_HOME` in a test instance.
pub fn servers_dir() -> Option<PathBuf> {
    Some(dove_home::data_local_dir()?.join("dove").join("servers"))
}

/// What a complete install folder says about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub version: String,
    /// The program, relative to the folder, for a downloaded one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin: Option<String>,
    /// Seconds since the Unix epoch.
    #[serde(default)]
    pub installed: u64,
}

/// The complete installs in `<servers>/<name>`: version and folder, the
/// newest install first.
pub fn installed(servers: &Path, name: &str) -> Vec<(Marker, PathBuf)> {
    let Ok(entries) = fs::read_dir(servers.join(name)) else {
        return Vec::new();
    };
    let mut found: Vec<(Marker, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let dir = entry.path();
            let text = fs::read_to_string(dir.join(MARKER)).ok()?;
            let marker: Marker = serde_json::from_str(&text).ok()?;
            Some((marker, dir))
        })
        .collect();
    found.sort_by(|a, b| b.0.installed.cmp(&a.0.installed).then_with(|| b.0.version.cmp(&a.0.version)));
    found
}

/// How far an install is.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    /// "Downloading taplo-windows-x86_64.zip (1.2 of 5.2 MB)", or a line of
    /// npm's output.
    pub message: String,
    /// Done so far, 0 to 1, when it is known.
    pub fraction: Option<f32>,
}

impl Progress {
    fn note(message: impl Into<String>) -> Self {
        Self { message: message.into(), fraction: None }
    }
}

/// Why dove can't install a server here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// The registry has no recipe for it.
    NoRecipe,
    /// Its project publishes no build for this platform.
    NoBuild(String),
    /// It is built or run with a toolchain dove doesn't install.
    Needs(Toolchain),
    /// There is no local data folder to install into.
    NoFolder,
}

impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Blocked::NoRecipe => f.write_str("dove has no way to install it"),
            Blocked::NoBuild(platform) => write!(f, "it publishes no build for {platform}"),
            Blocked::Needs(toolchain) => write!(f, "it needs {} ({}), which isn't installed", toolchain.name(), toolchain.url()),
            Blocked::NoFolder => f.write_str("there's no local data folder to install into"),
        }
    }
}

/// One thing an install does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Download Node.js into `<servers>/node/<version>`.
    Node { version: String, asset: Asset },
    /// Download the server's release file, check it and unpack it.
    /// `emulated`: an x64 build, for Windows on Arm to run under emulation
    /// (see [`crate::registry::emulated`]).
    Download { asset: Asset, emulated: bool },
    /// `npm install` the packages with Node.js at `node` (`None`: the one the
    /// step before installed), then check `package`'s integrity.
    Npm { node: Option<PathBuf>, packages: Vec<String>, package: String, integrity: String },
    /// `go install package` with the Go at `go`.
    Go { go: PathBuf, package: String },
    /// A virtual environment made with the Python at `python`, and
    /// `pip install package` into it.
    Pip { python: PathBuf, package: String },
}

/// What installing one server takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub server: String,
    /// `<servers>/<name>/<version>` is where it goes.
    pub name: String,
    pub version: String,
    pub servers: PathBuf,
    pub steps: Vec<Step>,
}

impl Plan {
    /// The folder the server is installed into.
    pub fn target(&self) -> PathBuf {
        self.servers.join(&self.name).join(&self.version)
    }

    /// Whether Node.js is installed along with it.
    pub fn installs_node(&self) -> bool {
        self.steps.iter().any(|step| matches!(step, Step::Node { .. }))
    }

    /// Whether it installs a build that runs under emulation.
    pub fn emulated(&self) -> bool {
        self.steps.iter().any(|step| matches!(step, Step::Download { emulated: true, .. }))
    }

    /// What it will do, in a line, for the UI to show before the user agrees.
    pub fn describe(&self) -> String {
        let steps: Vec<String> = self
            .steps
            .iter()
            .map(|step| match step {
                Step::Node { version, .. } => format!("Node.js {version}"),
                Step::Download { asset, emulated: false } => format!("download {}", file_name(&asset.url)),
                Step::Download { asset, emulated: true } => format!("download {} ({EMULATED})", file_name(&asset.url)),
                Step::Npm { packages, .. } => format!("npm install {}", packages.join(" ")),
                Step::Go { package, .. } => format!("go install {package}"),
                Step::Pip { package, .. } => format!("pip install {package}"),
            })
            .collect();
        format!("{} into {}", steps.join(", then "), self.target().display())
    }
}

/// What installing `server` takes on `machine`.
pub fn plan(registry: &Registry, server: &Server, machine: &Machine) -> Result<Plan, Blocked> {
    let install = server.install.as_ref().ok_or(Blocked::NoRecipe)?;
    let servers = machine.servers_dir.clone().ok_or(Blocked::NoFolder)?;
    let name = server.install_dir_name().ok_or(Blocked::NoRecipe)?.to_owned();
    let steps = match install {
        Install::Download { download, .. } => {
            let (asset, emulated) = match download.get(&machine.platform) {
                Some(asset) => (asset, false),
                None => crate::registry::emulated(&machine.platform)
                    .and_then(|platform| download.get(platform))
                    .map(|asset| (asset, true))
                    .ok_or_else(|| Blocked::NoBuild(machine.platform.clone()))?,
            };
            vec![Step::Download { asset: asset.clone(), emulated }]
        }
        Install::Npm { package, version, integrity, with, .. } => {
            let mut steps = Vec::new();
            let node = match locate::node(registry, machine) {
                Some(found) => Some(found.program),
                None => {
                    let asset = registry.node.download.get(&machine.platform).ok_or(Blocked::Needs(Toolchain::Node))?;
                    steps.push(Step::Node { version: registry.node.version.clone(), asset: asset.clone() });
                    None
                }
            };
            let mut packages = vec![format!("{package}@{version}")];
            packages.extend(with.iter().cloned());
            steps.push(Step::Npm { node, packages, package: package.clone(), integrity: integrity.clone() });
            steps
        }
        Install::Go { package, version } => {
            let go = (machine.which)("go").ok_or(Blocked::Needs(Toolchain::Go))?;
            vec![Step::Go { go, package: format!("{package}@{version}") }]
        }
        Install::Pip { package, version, .. } => {
            let python = ["python3", "python"]
                .into_iter()
                .filter_map(|program| (machine.which)(program))
                // The Microsoft Store's `python.exe` stub doesn't run.
                .find(|python| (machine.run)(python, &["--version".to_owned()]).is_some())
                .ok_or(Blocked::Needs(Toolchain::Python))?;
            vec![Step::Pip { python, package: format!("{package}=={version}") }]
        }
    };
    Ok(Plan { server: server.id.clone(), name, version: install.version().to_owned(), servers, steps })
}

/// Fetching a URL; the tests stand in for the network.
pub trait Fetch {
    /// Write the body of `url` to `out`, calling `progress` with the bytes
    /// so far and the total when known.
    fn fetch(&self, url: &str, out: &mut dyn Write, progress: &mut dyn FnMut(u64, Option<u64>), cancel: &AtomicBool) -> Result<()>;
}

/// Over HTTPS.
pub struct Http;

impl Fetch for Http {
    fn fetch(&self, url: &str, out: &mut dyn Write, progress: &mut dyn FnMut(u64, Option<u64>), cancel: &AtomicBool) -> Result<()> {
        // Archives can be large: connecting, the response headers and each
        // read are bounded instead of the whole transfer.
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .build()
            .new_agent();
        let mut response = agent.get(url).header("User-Agent", "dove").call().with_context(|| format!("requesting {url}"))?;
        let total = response.body().content_length().filter(|&total| total > 0);
        let mut reader = response.body_mut().as_reader();
        let mut buffer = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        loop {
            if cancel.load(Ordering::SeqCst) {
                bail!("cancelled");
            }
            let read = reader.read(&mut buffer).with_context(|| format!("downloading {url}"))?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read])?;
            done += read as u64;
            progress(done, total);
        }
        Ok(())
    }
}

/// Install the registry's Node.js into `<servers>/node/<version>`; the
/// program.
pub fn install_node(
    registry: &Registry,
    servers: &Path,
    fetch: &dyn Fetch,
    on_progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let platform = crate::registry::platform();
    let asset = registry.node.download.get(&platform).ok_or_else(|| anyhow!("Node.js publishes no build for {platform}"))?;
    node_into(servers, &registry.node.version, asset, fetch, on_progress, cancel)
}

fn node_into(
    servers: &Path,
    version: &str,
    asset: &Asset,
    fetch: &dyn Fetch,
    on_progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let target = install_into(&servers.join(NODE_DIR), version, Some(&asset.bin), cancel, |staging| {
        download(fetch, asset, staging, on_progress, cancel)
    })?;
    Ok(target.join(&asset.bin))
}

/// Carry out `plan` (blocking), reporting progress; the folder the server
/// went to. Only called once the user asked for it.
pub fn execute(
    plan: &Plan,
    server: &Server,
    fetch: &dyn Fetch,
    on_progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let mut node: Option<PathBuf> = None;
    for step in &plan.steps {
        if let Step::Node { version, asset } = step {
            node = Some(node_into(&plan.servers, version, asset, fetch, on_progress, cancel)?);
        }
    }
    let bin = plan.steps.iter().find_map(|step| match step {
        Step::Download { asset, .. } => Some(asset.bin.as_str()),
        _ => None,
    });
    let mut used_node = node.clone();
    install_into(&plan.servers.join(&plan.name), &plan.version, bin, cancel, |staging| {
        for step in &plan.steps {
            match step {
                Step::Node { .. } => {}
                Step::Download { asset, .. } => download(fetch, asset, staging, on_progress, cancel)?,
                Step::Npm { node: on_path, packages, package, integrity } => {
                    let node = on_path.clone().or_else(|| node.clone()).ok_or_else(|| anyhow!("Node.js wasn't installed"))?;
                    npm_install(&plan.servers, &node, packages, staging, on_progress, cancel)?;
                    check_integrity(staging, package, integrity)?;
                    used_node = Some(node);
                }
                Step::Go { go, package } => {
                    on_progress(Progress::note(format!("go install {package}")));
                    let mut command = Command::new(go);
                    command
                        .args(["install", package])
                        .env("GOBIN", staging)
                        .env("GOPATH", plan.servers.join(CACHE_DIR).join("go"))
                        // So the module cache can be removed like the rest.
                        .env("GOFLAGS", "-modcacherw");
                    run(command, on_progress, cancel)?;
                }
                Step::Pip { python, package } => {
                    on_progress(Progress::note("Making a Python environment"));
                    let venv = staging.join("venv");
                    let mut command = Command::new(python);
                    command.args(["-m", "venv"]).arg(&venv);
                    run(command, on_progress, cancel)?;
                    on_progress(Progress::note(format!("pip install {package}")));
                    let mut command = Command::new(locate::venv_python(&venv));
                    command.args(["-m", "pip", "install", "--disable-pip-version-check", "--no-input", package]);
                    run(command, on_progress, cancel)?;
                }
            }
        }
        verify(server, staging, used_node.as_deref(), bin, on_progress)
    })
}

/// The program installed in `dir` runs: it is there and, when the server
/// can say its version, says it.
fn verify(server: &Server, dir: &Path, node: Option<&Path>, bin: Option<&str>, on_progress: &mut dyn FnMut(Progress)) -> Result<()> {
    on_progress(Progress::note(format!("Checking {}", server.id)));
    let (program, mut args) =
        locate::managed_command(server, dir, node, bin).ok_or_else(|| anyhow!("{} has no program to run", server.id))?;
    if !program.is_file() {
        bail!("the install has no {}", program.display());
    }
    if let Some(script) = args.first().map(PathBuf::from).filter(|_| node.is_some())
        && !script.is_file()
    {
        bail!("the install has no {}", script.display());
    }
    let Some(version_args) = &server.version_args else {
        return Ok(());
    };
    // What runs the server (a script, `-m module`), then the version flag.
    args.truncate(args.len().saturating_sub(server.args.len()));
    args.extend(version_args.iter().cloned());
    match probe(&program, &args, VERIFY_TIMEOUT) {
        Some(_) => Ok(()),
        None => bail!("{} was installed but doesn't run ({} {})", server.id, program.display(), args.join(" ")),
    }
}

/// Remove every install of the server folder `name`.
pub fn remove(servers: &Path, name: &str) -> Result<()> {
    let dir = servers.join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).with_context(|| format!("removing {} (is the server still running?)", dir.display()))?;
    }
    Ok(())
}

/// Remove the installs of `name` other than `keep` (after an update).
/// Best effort: a folder still in use stays.
pub fn prune(servers: &Path, name: &str, keep: &str) {
    for (marker, dir) in installed(servers, name) {
        if marker.version != keep
            && let Err(err) = fs::remove_dir_all(&dir)
        {
            log::warn!("could not remove {}: {err}", dir.display());
        }
    }
}

/// Fill `<parent>/<version>.partial` with `fill`, mark it complete, then swap
/// it in for `<parent>/<version>`. On failure (or cancellation) the partial
/// folder is removed and any earlier install stays.
fn install_into(
    parent: &Path,
    version: &str,
    bin: Option<&str>,
    cancel: &AtomicBool,
    fill: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let staging = parent.join(format!("{version}.partial"));
    let target = parent.join(version);
    if staging.exists() {
        fs::remove_dir_all(&staging).with_context(|| format!("removing {}", staging.display()))?;
    }
    fs::create_dir_all(&staging).with_context(|| format!("creating {}", staging.display()))?;
    let result = fill(&staging).and_then(|()| {
        if cancel.load(Ordering::SeqCst) {
            bail!("cancelled");
        }
        let marker = Marker {
            version: version.to_owned(),
            bin: bin.map(str::to_owned),
            installed: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs()),
        };
        fs::write(staging.join(MARKER), serde_json::to_vec_pretty(&marker)?)?;
        if target.exists() {
            fs::remove_dir_all(&target)
                .with_context(|| format!("removing the earlier install at {} (is the server still running?)", target.display()))?;
        }
        fs::rename(&staging, &target).with_context(|| format!("moving the install into {}", target.display()))
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result.map(|()| target)
}

/// Download `asset` next to `dest`, check its SHA-256 and unpack it into
/// `dest`: a zip or tarball as it is, a gzipped or plain file as `bin`.
fn download(fetch: &dyn Fetch, asset: &Asset, dest: &Path, on_progress: &mut dyn FnMut(Progress), cancel: &AtomicBool) -> Result<()> {
    let name = file_name(&asset.url);
    let archive = dest.with_extension("download");
    let result = (|| {
        let mut hasher = Sha256::new();
        {
            let file = File::create(&archive).with_context(|| format!("creating {}", archive.display()))?;
            let mut out = HashingWriter { inner: BufWriter::new(file), hasher: &mut hasher };
            let mut reported: Option<Instant> = None;
            fetch.fetch(
                &asset.url,
                &mut out,
                &mut |done, total| {
                    if reported.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL) {
                        reported = Some(Instant::now());
                        on_progress(download_progress(name, done, total));
                    }
                },
                cancel,
            )?;
            out.inner.flush()?;
        }
        let actual = hex(&hasher.finalize());
        if actual != asset.sha256 {
            bail!("{name} doesn't match its checksum (SHA-256 {actual}, expected {}): not installed", asset.sha256);
        }
        on_progress(Progress::note(format!("Unpacking {name}")));
        let file = File::open(&archive).with_context(|| format!("opening {}", archive.display()))?;
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".zip") {
            unzip(file, dest, cancel)
        } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            untar(BoundedReader::new(flate2::read::GzDecoder::new(file), MAX_ARCHIVE_BYTES), dest, cancel)
        } else {
            let out = safe_join(dest, &asset.bin).ok_or_else(|| anyhow!("unsafe program path {:?}", asset.bin))?;
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut target = File::create(&out).with_context(|| format!("creating {}", out.display()))?;
            if lower.ends_with(".gz") {
                io::copy(&mut BoundedReader::new(flate2::read::GzDecoder::new(file), MAX_ARCHIVE_BYTES), &mut target)?;
            } else {
                io::copy(&mut BoundedReader::new(file, MAX_ARCHIVE_BYTES), &mut target)?;
            }
            drop(target);
            Ok(dove_os::paths::make_executable(&out, None)?)
        }
    })();
    let _ = fs::remove_file(&archive);
    result
}

struct HashingWriter<'a, W: Write> {
    inner: W,
    hasher: &'a mut Sha256,
}

impl<W: Write> Write for HashingWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The last part of a URL's path.
fn file_name(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

fn download_progress(name: &str, done: u64, total: Option<u64>) -> Progress {
    let mb = |bytes: u64| bytes as f64 / 1_000_000.0;
    match total {
        Some(total) => Progress {
            message: format!("Downloading {name} ({:.1} of {:.1} MB)", mb(done), mb(total)),
            fraction: Some((done as f64 / total as f64).min(1.0) as f32),
        },
        None => Progress::note(format!("Downloading {name} ({:.1} MB)", mb(done))),
    }
}

/// `npm install` `packages` into `dest`, with npm run by `node` itself (no
/// shell shims), its cache in dove's folder.
fn npm_install(
    servers: &Path,
    node: &Path,
    packages: &[String],
    dest: &Path,
    on_progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
) -> Result<()> {
    on_progress(Progress::note(format!("npm install {}", packages.join(" "))));
    let mut command = match locate::npm_cli(node) {
        Some(cli) => {
            let mut command = Command::new(node);
            command.arg(cli);
            command
        }
        None => Command::new(locate::sibling_npm(node).ok_or_else(|| anyhow!("Node.js at {} has no npm", node.display()))?),
    };
    let prefix = real_prefix(dest);
    command
        .args(["install", "--ignore-scripts", "--no-fund", "--no-audit", "--no-save", "--loglevel=warn", "--prefix"])
        .arg(&prefix)
        .args(packages)
        .env("npm_config_cache", servers.join(CACHE_DIR).join("npm"))
        .env("npm_config_update_notifier", "false");
    // Keep the chosen `node` first on PATH for npm itself (`--ignore-scripts` disables lifecycle scripts).
    if let Some(dir) = node.parent()
        && let Ok(path) = std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(dove_os::paths::path_dirs()))
    {
        command.env("PATH", path);
    }
    run(command, on_progress, cancel)
}

/// `path` with symlinks resolved, without Windows's verbatim `\\?\` prefix
/// (npm writes relative lockfile keys when `--prefix` passes through a
/// symlink, and doesn't accept `\\?\` prefixes).
fn real_prefix(path: &Path) -> PathBuf {
    let Ok(real) = fs::canonicalize(path) else {
        return path.to_path_buf();
    };
    #[cfg(windows)]
    if let Some(stripped) = real.to_str().and_then(|text| text.strip_prefix(r"\\?\"))
        && !stripped.starts_with(r"UNC\")
    {
        return PathBuf::from(stripped);
    }
    real
}

/// Find `package`'s entry in `node_modules/.package-lock.json`'s `packages`
/// map. npm 11 writes relative keys (`../../../real/path/node_modules/<pkg>`)
/// when `--prefix` passed through a symlink.
fn lock_package<'a>(packages: &'a serde_json::Map<String, serde_json::Value>, package: &str) -> Option<&'a serde_json::Value> {
    let direct = format!("node_modules/{package}");
    if let Some(entry) = packages.get(&direct) {
        return Some(entry);
    }
    let suffix = format!("/node_modules/{package}");
    packages.iter().find_map(|(key, value)| {
        let normalized = key.replace('\\', "/");
        let before = normalized.strip_suffix(&suffix)?;
        (before.starts_with("..") && !before.contains("/node_modules/")).then_some(value)
    })
}

/// What npm installed for `package` is what the registry pins.
fn check_integrity(dest: &Path, package: &str, integrity: &str) -> Result<()> {
    let lock = dest.join("node_modules").join(".package-lock.json");
    let text = fs::read_to_string(&lock).with_context(|| format!("reading {}", lock.display()))?;
    let lock: serde_json::Value = serde_json::from_str(&text).with_context(|| format!("parsing {}", lock.display()))?;
    let installed = lock
        .get("packages")
        .and_then(serde_json::Value::as_object)
        .and_then(|packages| lock_package(packages, package))
        .and_then(|entry| entry.get("integrity"))
        .and_then(serde_json::Value::as_str);
    match installed {
        Some(installed) if installed == integrity => Ok(()),
        Some(installed) => bail!("npm installed a {package} that doesn't match its checksum ({installed}): not installed"),
        None => bail!("npm didn't record {package}'s checksum: not installed"),
    }
}

/// Run `program args` without a console window and without input, for at
/// most `timeout`; what it printed, when it exited successfully.
pub fn probe(program: &Path, args: &[String], timeout: Duration) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // A group of its own, so cancelling reaches what it starts.
    dove_os::spawn::own_group(dove_os::spawn::quiet(&mut command));
    let mut child = command.spawn().ok()?;
    let (lines, received) = mpsc::channel();
    let readers = [
        child.stdout.take().map(|out| dove_build::read_lines(out, lines.clone())),
        child.stderr.take().map(|err| dove_build::read_lines(err, lines.clone())),
    ];
    drop(lines);
    let deadline = Instant::now() + timeout;
    let mut output = String::new();
    loop {
        match received.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(line) => {
                if output.len() < 64 * 1024 {
                    output.push_str(&line);
                    output.push('\n');
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                dove_os::process::kill_tree(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    for reader in readers.into_iter().flatten() {
        let _ = reader.join();
    }
    child.wait().ok()?.success().then_some(output)
}

/// Run a tool without a console window, its output lines as progress; kill
/// it (and what it started) when cancelled.
fn run(mut command: Command, on_progress: &mut dyn FnMut(Progress), cancel: &AtomicBool) -> Result<()> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // A group of its own, so cancelling reaches what it starts.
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
                on_progress(Progress::note(line));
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

/// Maximum entries extracted from a single server archive (zip/tar bomb cap).
const MAX_ARCHIVE_ENTRIES: usize = 10_000;
/// Maximum total uncompressed bytes extracted from a single server archive (512 MiB).
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// A `Read` wrapper that stops decompression once more than `limit` bytes have
/// been produced.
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

/// Extract a zip into `dest`, refusing any member that would land outside
/// it or exceed archive-bomb entry/byte caps. Links are skipped.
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
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::registry::registry;

    /// Hands out fixed bytes for any URL, remembering what was asked for.
    struct Canned {
        body: Vec<u8>,
        asked: RefCell<Vec<String>>,
    }

    impl Fetch for Canned {
        fn fetch(&self, url: &str, out: &mut dyn Write, progress: &mut dyn FnMut(u64, Option<u64>), _: &AtomicBool) -> Result<()> {
            self.asked.borrow_mut().push(url.to_owned());
            out.write_all(&self.body)?;
            progress(self.body.len() as u64, Some(self.body.len() as u64));
            Ok(())
        }
    }

    fn machine<'a>(
        servers: &Path,
        platform: &str,
        which: &'a dyn Fn(&str) -> Option<PathBuf>,
        run: &'a dyn Fn(&Path, &[String]) -> Option<String>,
    ) -> Machine<'a> {
        Machine { which, run, servers_dir: Some(servers.to_path_buf()), platform: platform.to_owned() }
    }

    #[test]
    fn plans_follow_the_recipe_and_the_machine() {
        let registry = registry();
        let servers = Path::new("/data/dove/servers");
        let nothing = |_: &str| None;
        let no_run = |_: &Path, _: &[String]| None;

        // A download: the platform's file.
        let taplo = registry.server("taplo").unwrap();
        let windows = plan(registry, taplo, &machine(servers, "windows-x86_64", &nothing, &no_run)).unwrap();
        let Step::Download { asset, emulated: false } = &windows.steps[0] else { panic!("{windows:?}") };
        assert!(asset.url.ends_with("taplo-windows-x86_64.zip"));
        assert_eq!(windows.target(), servers.join("taplo").join("0.10.0"));
        assert_eq!(plan(registry, taplo, &machine(servers, "plan9-mips", &nothing, &no_run)), Err(Blocked::NoBuild("plan9-mips".into())));
        // Windows on Arm: its own build where there is one, else the x64
        // build under emulation; Linux on Arm doesn't run x64 builds.
        let arm = plan(registry, taplo, &machine(servers, "windows-aarch64", &nothing, &no_run)).unwrap();
        assert!(matches!(&arm.steps[0], Step::Download { asset, emulated: false } if asset.url.ends_with("taplo-windows-aarch64.zip")));
        let clangd = registry.server("clangd").unwrap();
        let arm = plan(registry, clangd, &machine(servers, "windows-aarch64", &nothing, &no_run)).unwrap();
        assert!(arm.emulated());
        let x64 = plan(registry, clangd, &machine(servers, "windows-x86_64", &nothing, &no_run)).unwrap();
        assert!(!x64.emulated());
        let (Step::Download { asset: arm, .. }, Step::Download { asset: x64, .. }) = (&arm.steps[0], &x64.steps[0]) else { panic!() };
        assert_eq!(arm, x64);
        assert_eq!(
            plan(registry, clangd, &machine(servers, "linux-aarch64", &nothing, &no_run)),
            Err(Blocked::NoBuild("linux-aarch64".into()))
        );

        // An npm package without Node.js: Node.js first, then npm with it.
        let json = registry.server("vscode-json-language-server").unwrap();
        let fresh = plan(registry, json, &machine(servers, "windows-x86_64", &nothing, &no_run)).unwrap();
        assert!(fresh.installs_node());
        assert!(matches!(&fresh.steps[1], Step::Npm { node: None, packages, .. } if packages == &["vscode-langservers-extracted@4.10.0"]));
        assert_eq!(fresh.target(), servers.join("vscode-langservers-extracted").join("4.10.0"));
        assert!(fresh.describe().starts_with("Node.js 24.22.3, then npm install vscode-langservers-extracted@4.10.0 into "));

        // With a recent Node.js on PATH, only npm, run by it.
        let on_path = |program: &str| (program == "node").then(|| PathBuf::from("/usr/bin/node"));
        let recent = |_: &Path, _: &[String]| Some("v24.1.0\n".to_owned());
        let with_node = plan(registry, json, &machine(servers, "linux-x86_64", &on_path, &recent)).unwrap();
        assert_eq!(with_node.steps.len(), 1);
        assert!(matches!(&with_node.steps[0], Step::Npm { node: Some(node), .. } if node == Path::new("/usr/bin/node")));
        // An old one is passed over.
        let old = |_: &Path, _: &[String]| Some("v18.20.0\n".to_owned());
        assert!(plan(registry, json, &machine(servers, "linux-x86_64", &on_path, &old)).unwrap().installs_node());

        // The TypeScript server brings the compiler along.
        let ts = plan(registry, registry.server("tsserver").unwrap(), &machine(servers, "linux-x86_64", &on_path, &recent)).unwrap();
        assert!(matches!(&ts.steps[0], Step::Npm { packages, .. } if packages.len() == 2 && packages[1].starts_with("typescript@")));

        // gopls needs Go, which dove doesn't install.
        let gopls = registry.server("gopls").unwrap();
        assert_eq!(plan(registry, gopls, &machine(servers, "windows-x86_64", &nothing, &no_run)), Err(Blocked::Needs(Toolchain::Go)));
        let go = |program: &str| (program == "go").then(|| PathBuf::from("C:/Go/bin/go.exe"));
        let with_go = plan(registry, gopls, &machine(servers, "windows-x86_64", &go, &no_run)).unwrap();
        assert!(matches!(&with_go.steps[0], Step::Go { package, .. } if package == "golang.org/x/tools/gopls@v0.24.0"));

        // pylsp needs a Python that runs (not the Store's stub).
        let pylsp = registry.server("pylsp").unwrap();
        let stub = |program: &str| (program == "python").then(|| PathBuf::from("C:/WindowsApps/python.exe"));
        assert_eq!(plan(registry, pylsp, &machine(servers, "windows-x86_64", &stub, &no_run)), Err(Blocked::Needs(Toolchain::Python)));
        let runs = |_: &Path, _: &[String]| Some("Python 3.13.1".to_owned());
        assert!(matches!(&plan(registry, pylsp, &machine(servers, "windows-x86_64", &stub, &runs)).unwrap().steps[0], Step::Pip { .. }));
    }

    fn fake_server(bin: &str) -> (Server, Asset) {
        let asset = Asset { url: "https://example.com/fls".into(), sha256: hex(&Sha256::digest(b"#!fls\n")), bin: bin.into() };
        let server = Server {
            id: "fls".into(),
            command: "fls".into(),
            args: Vec::new(),
            version_args: None,
            root_markers: Vec::new(),
            compile_commands: false,
            initialization_options: None,
            settings: None,
            install: Some(Install::Download { version: "1.0".into(), download: [("test".to_owned(), asset.clone())].into() }),
        };
        (server, asset)
    }

    #[test]
    fn a_download_is_checked_then_put_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let (server, asset) = fake_server("bin/fls");
        let plan = Plan {
            server: "fls".into(),
            name: "fls".into(),
            version: "1.0".into(),
            servers: dir.path().to_path_buf(),
            steps: vec![Step::Download { asset, emulated: false }],
        };
        let fetch = Canned { body: b"#!fls\n".to_vec(), asked: RefCell::default() };
        let mut messages = Vec::new();
        let target = execute(&plan, &server, &fetch, &mut |progress| messages.push(progress.message), &AtomicBool::new(false)).unwrap();
        assert_eq!(target, dir.path().join("fls").join("1.0"));
        assert_eq!(fs::read(target.join("bin").join("fls")).unwrap(), b"#!fls\n");
        let installs = installed(dir.path(), "fls");
        assert_eq!(installs.len(), 1);
        assert_eq!((installs[0].0.version.as_str(), installs[0].0.bin.as_deref()), ("1.0", Some("bin/fls")));
        assert!(messages.iter().any(|message| message.starts_with("Downloading fls")), "{messages:?}");
        assert!(!dir.path().join("fls").join("1.0.partial").exists());

        remove(dir.path(), "fls").unwrap();
        assert!(installed(dir.path(), "fls").is_empty());
    }

    #[test]
    fn a_download_that_fails_its_checksum_installs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (server, asset) = fake_server("fls");
        // An earlier install stays as it was.
        let earlier = dir.path().join("fls").join("1.0");
        fs::create_dir_all(&earlier).unwrap();
        fs::write(earlier.join("fls"), "old").unwrap();
        fs::write(earlier.join(MARKER), r#"{"version":"1.0","bin":"fls","installed":1}"#).unwrap();
        let plan = Plan {
            server: "fls".into(),
            name: "fls".into(),
            version: "1.0".into(),
            servers: dir.path().to_path_buf(),
            steps: vec![Step::Download { asset, emulated: false }],
        };
        let tampered = Canned { body: b"#!evil\n".to_vec(), asked: RefCell::default() };
        let err = execute(&plan, &server, &tampered, &mut |_| {}, &AtomicBool::new(false)).unwrap_err().to_string();
        assert!(err.contains("doesn't match its checksum"), "{err}");
        assert_eq!(fs::read_to_string(earlier.join("fls")).unwrap(), "old");
        let left: Vec<String> =
            fs::read_dir(dir.path().join("fls")).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left, ["1.0"], "no partial folder or download is left behind");
    }

    #[test]
    fn npm_integrity_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("node_modules");
        fs::create_dir_all(&modules).unwrap();
        fs::write(
            modules.join(".package-lock.json"),
            r#"{"packages": {"node_modules/yaml-language-server": {"version": "2.0.0", "integrity": "sha512-good"}}}"#,
        )
        .unwrap();
        check_integrity(dir.path(), "yaml-language-server", "sha512-good").unwrap();
        let err = check_integrity(dir.path(), "yaml-language-server", "sha512-pinned").unwrap_err().to_string();
        assert!(err.contains("doesn't match its checksum"), "{err}");
        assert!(check_integrity(dir.path(), "taplo", "sha512-x").is_err());

        // npm 11 writes a relative path when `--prefix` passes through a symlink.
        fs::write(
            modules.join(".package-lock.json"),
            r#"{"packages": {
                "../../../private/tmp/dove/servers/tsserver/5.1.3.partial/node_modules/typescript-language-server": {
                    "version": "5.1.3",
                    "integrity": "sha512-ts"
                },
                "node_modules/other/node_modules/nested-pkg": {
                    "version": "1.0.0",
                    "integrity": "sha512-nested"
                }
            }}"#,
        )
        .unwrap();
        check_integrity(dir.path(), "typescript-language-server", "sha512-ts").unwrap();
        assert!(
            check_integrity(dir.path(), "nested-pkg", "sha512-nested").is_err(),
            "nested transitive dependencies must not match top-level packages"
        );
    }

    #[test]
    fn archive_paths_stay_inside() {
        let root = Path::new("/root");
        assert_eq!(safe_join(root, "bin/clangd"), Some(root.join("bin").join("clangd")));
        assert_eq!(safe_join(root, "../evil"), None);
        assert_eq!(safe_join(root, "/etc/passwd"), None);
        assert_eq!(safe_join(root, "C:/Windows"), None);
        assert_eq!(safe_join(root, "./"), None);
    }

    #[test]
    fn untar_enforces_entry_and_decompressed_byte_caps() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let mut raw = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut raw);
            let payload = vec![b'z'; 4096];
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_cksum();
            builder.append_data(&mut header, "bin/server", &payload[..]).unwrap();
            builder.finish().unwrap();
        }
        assert!(untar_with_limits(&raw[..], dir.path(), &cancel, 10, 1024).is_err());
        assert!(untar_with_limits(&raw[..], dir.path(), &cancel, 0, 1024 * 1024).is_err());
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
