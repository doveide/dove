//! Cross-platform in-app release installer: matches the current OS, CPU
//! architecture, and installation layout to a GitHub release asset, downloads
//! it with progress and cancellation, verifies its SHA-256 against `SHA256SUMS`
//! (or the asset's GitHub digest), and applies the update cleanly.

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

/// Maximum time allowed for downloading a release asset.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// Maximum size of `SHA256SUMS` we will read into memory (1 MiB).
const MAX_SUMS_BYTES: usize = 1024 * 1024;
/// Buffer size for streaming downloads and SHA-256 verification.
const CHUNK_SIZE: usize = 64 * 1024;
/// Minimum interval between progress UI callbacks during a download.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(60);

/// One downloadable asset attached to a GitHub release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Optional digest from the GitHub Release API (e.g. `"sha256:..."`).
    pub digest: Option<String>,
}

/// Operating system for release asset selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetOs {
    Windows,
    MacOs,
    Linux,
    Other,
}

impl TargetOs {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "windows" => Self::Windows,
            "macos" => Self::MacOs,
            "linux" => Self::Linux,
            _ => Self::Other,
        }
    }
}

/// CPU architecture for release asset selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetArch {
    X86_64,
    Aarch64,
    Other,
}

impl TargetArch {
    pub fn current() -> Self {
        match std::env::consts::ARCH {
            "x86_64" => Self::X86_64,
            "aarch64" => Self::Aarch64,
            _ => Self::Other,
        }
    }
}

/// Runtime environment facts used to pick an update strategy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallEnv {
    pub os: TargetOs,
    pub arch: TargetArch,
    pub current_exe: PathBuf,
    /// Path to the running `.AppImage` when launched as a Linux AppImage.
    pub appimage: Option<PathBuf>,
    /// Whether the target install directory (or AppImage parent) is writable
    /// by the current user without elevation.
    pub dir_writable: bool,
    /// Windows: whether Inno Setup's uninstaller (`unins000.exe`) sits beside
    /// `dove.exe`.
    pub has_uninstaller: bool,
    /// Whether `current_exe` is inside a Cargo `target/debug` or
    /// `target/release` build tree.
    pub in_target_dir: bool,
}

impl InstallEnv {
    pub fn current() -> Self {
        let os = TargetOs::current();
        let arch = TargetArch::current();
        let current_exe = std::env::current_exe().unwrap_or_default();
        let appimage =
            if os == TargetOs::Linux { std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|path| path.is_file()) } else { None };
        let in_target_dir = is_cargo_target_exe(&current_exe);
        let has_uninstaller = os == TargetOs::Windows
            && current_exe.parent().is_some_and(|dir| dir.join("unins000.exe").is_file() || dir.join("unins001.exe").is_file());
        let writable_dir = match os {
            TargetOs::MacOs => enclosing_app_bundle(&current_exe).and_then(|bundle| bundle.parent().map(Path::to_path_buf)),
            TargetOs::Linux => appimage.as_deref().unwrap_or(&current_exe).parent().map(Path::to_path_buf),
            _ => current_exe.parent().map(Path::to_path_buf),
        };
        let dir_writable = writable_dir.as_deref().is_some_and(dir_is_writable);
        Self { os, arch, current_exe, appimage, dir_writable, has_uninstaller, in_target_dir }
    }
}

/// How an in-app update will be applied once downloaded and verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// Windows Inno Setup installer (`dove-<ver>-x64-setup.exe`).
    WindowsSetup { asset: ReleaseAsset },
    /// Windows portable/user-folder zip (`dove-<ver>-x64.zip`) swapped in place.
    WindowsZip { asset: ReleaseAsset, target_exe: PathBuf },
    /// macOS zipped app bundle (`dove-<ver>-arm64.zip`) swapped in place.
    MacAppZip { asset: ReleaseAsset, app_bundle: PathBuf },
    /// Linux AppImage (`dove-<ver>-linux-<arch>.AppImage`) atomically replaced.
    LinuxAppImage { asset: ReleaseAsset, target: PathBuf },
    /// Linux release tarball (`dove-<ver>-linux-<arch>.tar.gz`) extracting `dove`.
    LinuxTarball { asset: ReleaseAsset, target_exe: PathBuf },
}

impl InstallKind {
    pub fn asset(&self) -> &ReleaseAsset {
        match self {
            Self::WindowsSetup { asset }
            | Self::WindowsZip { asset, .. }
            | Self::MacAppZip { asset, .. }
            | Self::LinuxAppImage { asset, .. }
            | Self::LinuxTarball { asset, .. } => asset,
        }
    }

    /// Short verb shown on the primary action button once the update is staged.
    pub fn restart_label(&self) -> &'static str {
        match self {
            Self::WindowsSetup { .. } => "Close & run installer",
            Self::WindowsZip { .. } | Self::MacAppZip { .. } | Self::LinuxAppImage { .. } | Self::LinuxTarball { .. } => {
                "Restart to update"
            }
        }
    }
}

/// Outcome of planning an update for the current machine and installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallPlan {
    Ready { kind: InstallKind, checksums: Option<ReleaseAsset> },
    Manual { reason: String },
}

/// A downloaded and SHA-256-verified release package ready to apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedUpdate {
    pub version: String,
    pub kind: InstallKind,
    pub staged_file: PathBuf,
}

/// Whether `exe` lives inside a Cargo `target/{debug,release,profiling}` tree.
pub fn is_cargo_target_exe(exe: &Path) -> bool {
    let parts: Vec<&str> = exe.components().filter_map(|c| c.as_os_str().to_str()).collect();
    parts.windows(2).any(|pair| {
        pair[0].eq_ignore_ascii_case("target")
            && (pair[1].eq_ignore_ascii_case("debug")
                || pair[1].eq_ignore_ascii_case("release")
                || pair[1].eq_ignore_ascii_case("profiling"))
    })
}

/// Given `.../Dove.app/Contents/MacOS/dove`, return `.../Dove.app`.
pub fn enclosing_app_bundle(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    if !macos.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("MacOS")) {
        return None;
    }
    let contents = macos.parent()?;
    if !contents.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("Contents")) {
        return None;
    }
    let bundle = contents.parent()?;
    let is_app = bundle.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
    is_app.then(|| bundle.to_path_buf())
}

/// Check if `dir` allows creating and removing a probe file.
fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".dove-update-probe-{}", std::process::id()));
    match fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn find_asset<'a>(assets: &'a [ReleaseAsset], name: &str) -> Option<&'a ReleaseAsset> {
    assets.iter().find(|asset| asset.name == name)
}

/// Decide how to install `version` from `assets` on `env`.
pub fn plan_install(version: &str, assets: &[ReleaseAsset], env: &InstallEnv) -> InstallPlan {
    if env.in_target_dir {
        return InstallPlan::Manual {
            reason: "Running from a local Cargo build. Rebuild with `make update` or open the release on GitHub.".to_owned(),
        };
    }
    let checksums = find_asset(assets, "SHA256SUMS").cloned();
    match env.os {
        TargetOs::Windows => {
            let arch_tag = match env.arch {
                TargetArch::X86_64 => "x64",
                TargetArch::Aarch64 => "arm64",
                TargetArch::Other => {
                    return InstallPlan::Manual {
                        reason: format!("No automatic Windows installer is available for this CPU architecture ({version})."),
                    };
                }
            };
            let setup_name = format!("dove-{version}-{arch_tag}-setup.exe");
            let zip_name = format!("dove-{version}-{arch_tag}.zip");
            let setup = find_asset(assets, &setup_name).cloned();
            let zip = find_asset(assets, &zip_name).cloned();
            if env.has_uninstaller || !env.dir_writable {
                if let Some(asset) = setup {
                    return InstallPlan::Ready { kind: InstallKind::WindowsSetup { asset }, checksums };
                }
            } else if let Some(asset) = zip {
                return InstallPlan::Ready { kind: InstallKind::WindowsZip { asset, target_exe: env.current_exe.clone() }, checksums };
            } else if let Some(asset) = setup {
                return InstallPlan::Ready { kind: InstallKind::WindowsSetup { asset }, checksums };
            }
            InstallPlan::Manual {
                reason: format!("No Windows {arch_tag} package was published for Dove {version}. Open GitHub Releases for details."),
            }
        }
        TargetOs::MacOs => {
            let Some(app_bundle) = enclosing_app_bundle(&env.current_exe) else {
                return InstallPlan::Manual {
                    reason: "Running outside a Dove.app bundle. Update with Homebrew (`brew upgrade --cask dove`) or open GitHub Releases."
                        .to_owned(),
                };
            };
            let in_dmg = app_bundle.starts_with("/Volumes/");
            if in_dmg || !env.dir_writable {
                return InstallPlan::Manual {
                    reason: "Dove.app is in a read-only location. Move it to Applications or update from GitHub Releases.".to_owned(),
                };
            }
            let arch_tag = match env.arch {
                TargetArch::Aarch64 => "arm64",
                TargetArch::X86_64 => "x86_64",
                TargetArch::Other => {
                    return InstallPlan::Manual { reason: format!("No macOS package is available for this CPU architecture ({version}).") };
                }
            };
            let zip_name = format!("dove-{version}-{arch_tag}.zip");
            if let Some(asset) = find_asset(assets, &zip_name).cloned() {
                InstallPlan::Ready { kind: InstallKind::MacAppZip { asset, app_bundle }, checksums }
            } else {
                InstallPlan::Manual {
                    reason: format!("No macOS {arch_tag} package was published for Dove {version}. Open GitHub Releases for details."),
                }
            }
        }
        TargetOs::Linux => {
            let arch_tag = match env.arch {
                TargetArch::X86_64 => "x86_64",
                TargetArch::Aarch64 => "aarch64",
                TargetArch::Other => {
                    return InstallPlan::Manual { reason: format!("No Linux package is available for this CPU architecture ({version}).") };
                }
            };
            if let Some(target) = env.appimage.clone() {
                if !env.dir_writable {
                    return InstallPlan::Manual {
                        reason: "This AppImage is in a read-only folder. Download the new AppImage from GitHub Releases.".to_owned(),
                    };
                }
                let name = format!("dove-{version}-linux-{arch_tag}.AppImage");
                return match find_asset(assets, &name).cloned() {
                    Some(asset) => InstallPlan::Ready { kind: InstallKind::LinuxAppImage { asset, target }, checksums },
                    None => InstallPlan::Manual {
                        reason: format!("No Linux {arch_tag} AppImage was published for Dove {version}. Open GitHub Releases for details."),
                    },
                };
            }
            if !env.dir_writable {
                return InstallPlan::Manual {
                    reason: "Dove is installed in a system folder that requires administrator permissions. Update via your package manager or GitHub Releases.".to_owned(),
                };
            }
            let name = format!("dove-{version}-linux-{arch_tag}.tar.gz");
            match find_asset(assets, &name).cloned() {
                Some(asset) => {
                    InstallPlan::Ready { kind: InstallKind::LinuxTarball { asset, target_exe: env.current_exe.clone() }, checksums }
                }
                None => InstallPlan::Manual {
                    reason: format!("No Linux {arch_tag} tarball was published for Dove {version}. Open GitHub Releases for details."),
                },
            }
        }
        TargetOs::Other => InstallPlan::Manual {
            reason: "Automatic updates are not supported on this operating system. Open GitHub Releases to download manually.".to_owned(),
        },
    }
}

/// Check whether `hex` is a valid 64-character SHA-256 hex digest.
fn normalize_sha256(hex: &str) -> Option<String> {
    let trimmed = hex.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) { Some(trimmed.to_ascii_lowercase()) } else { None }
}

/// Look up `filename`'s SHA-256 digest in a `sha256sum`-formatted manifest.
pub fn parse_sha256sums(text: &str, filename: &str) -> Option<String> {
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let hash = parts.next()?;
        let rest = parts.next()?.trim_start();
        let entry_name = rest.strip_prefix('*').unwrap_or(rest);
        let entry_name = entry_name.strip_prefix("./").unwrap_or(entry_name);
        if entry_name == filename {
            return normalize_sha256(hash);
        }
    }
    None
}

/// Resolve the expected SHA-256 hex digest for `asset`, preferring `SHA256SUMS`
/// and falling back to GitHub's `digest` field (`"sha256:..."`).
pub fn expected_sha256(asset: &ReleaseAsset, sums_text: Option<&str>) -> Option<String> {
    if let Some(sums) = sums_text
        && let Some(hash) = parse_sha256sums(sums, &asset.name)
    {
        return Some(hash);
    }
    let digest = asset.digest.as_deref()?;
    let hex = digest.strip_prefix("sha256:").or_else(|| digest.strip_prefix("SHA256:"))?;
    normalize_sha256(hex)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Compute the lowercase hex SHA-256 of a file on disk.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; CHUNK_SIZE];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

fn updates_staging_dir(version: &str) -> PathBuf {
    let safe_version: String =
        version.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    dove_home::data_dir().unwrap_or_else(std::env::temp_dir).join("updates").join(format!("v{safe_version}"))
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(DOWNLOAD_TIMEOUT)).build().into()
}

fn fetch_sums(asset: &ReleaseAsset) -> Result<String, String> {
    let agent = http_agent();
    let mut response = agent
        .get(&asset.url)
        .header("user-agent", concat!("dove/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|err| format!("Couldn't download SHA256SUMS: {err}"))?;
    let mut text = String::new();
    response
        .body_mut()
        .as_reader()
        .take((MAX_SUMS_BYTES + 1) as u64)
        .read_to_string(&mut text)
        .map_err(|err| format!("Couldn't read SHA256SUMS: {err}"))?;
    if text.len() > MAX_SUMS_BYTES {
        return Err("SHA256SUMS exceeded maximum expected size.".to_owned());
    }
    Ok(text)
}

/// Download the planned release asset, verify its SHA-256 digest, and return a
/// [`StagedUpdate`] ready to apply.
pub fn download_and_stage(
    version: &str,
    kind: &InstallKind,
    checksums: Option<&ReleaseAsset>,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<StagedUpdate, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Update cancelled.".to_owned());
    }
    let asset = kind.asset();
    let sums_text = match checksums {
        Some(sums) => fetch_sums(sums).ok(),
        None => None,
    };
    let expected = expected_sha256(asset, sums_text.as_deref())
        .ok_or_else(|| format!("Release {version} has no SHA-256 checksum for {}; refusing to install unverified package.", asset.name))?;

    let dir = updates_staging_dir(version);
    fs::create_dir_all(&dir).map_err(|err| format!("Couldn't create update folder: {err}"))?;
    let final_path = dir.join(&asset.name);

    // Reuse an already-downloaded file if its checksum matches.
    if final_path.is_file() && sha256_file(&final_path).ok().as_deref() == Some(expected.as_str()) {
        let len = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(asset.size);
        on_progress(len, Some(len));
        return Ok(StagedUpdate { version: version.to_owned(), kind: kind.clone(), staged_file: final_path });
    }

    let part_path = dir.join(format!("{}.part.{}", asset.name, std::process::id()));
    let agent = http_agent();
    let mut response = agent
        .get(&asset.url)
        .header("user-agent", concat!("dove/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|err| format!("Couldn't download {}: {err}", asset.name))?;

    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| (asset.size > 0).then_some(asset.size));

    let mut file = File::create(&part_path).map_err(|err| format!("Couldn't create {}: {err}", part_path.display()))?;
    let mut hasher = Sha256::new();
    let mut reader = response.body_mut().as_reader();
    let mut buf = [0u8; CHUNK_SIZE];
    let mut downloaded = 0u64;
    let mut last_report = Instant::now();
    on_progress(0, total);

    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err("Update cancelled.".to_owned());
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                drop(file);
                let _ = fs::remove_file(&part_path);
                return Err(format!("Download interrupted: {err}"));
            }
        };
        if let Err(err) = file.write_all(&buf[..n]) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(format!("Couldn't write update file: {err}"));
        }
        hasher.update(&buf[..n]);
        downloaded += n as u64;
        if last_report.elapsed() >= PROGRESS_INTERVAL {
            on_progress(downloaded, total);
            last_report = Instant::now();
        }
    }
    if let Err(err) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(format!("Couldn't flush update file: {err}"));
    }
    drop(file);
    on_progress(downloaded, total.or(Some(downloaded)));

    let actual = hex_encode(&hasher.finalize());
    if actual != expected {
        let _ = fs::remove_file(&part_path);
        return Err(format!("Checksum mismatch for {}: expected {expected}, got {actual}. Download discarded.", asset.name));
    }

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|err| {
        let _ = fs::remove_file(&part_path);
        format!("Couldn't finalize downloaded package: {err}")
    })?;

    Ok(StagedUpdate { version: version.to_owned(), kind: kind.clone(), staged_file: final_path })
}

/// Whether `entry_path` is a safe relative archive path whose basename matches
/// `expected_name` with no traversal components (`..`, root, or prefix).
fn safe_matching_entry(entry_path: &Path, expected_name: &str) -> bool {
    let mut last = None;
    for component in entry_path.components() {
        match component {
            Component::Normal(part) => last = Some(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    last.and_then(|s| s.to_str()).is_some_and(|name| name.eq_ignore_ascii_case(expected_name))
}

/// Extract a single named binary (e.g. `dove.exe`) from a `.zip` archive into
/// `dest`, rejecting path traversal entries.
pub fn extract_zip_binary(zip_path: &Path, binary_name: &str, dest: &Path) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|err| format!("Couldn't open {}: {err}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|err| format!("Couldn't read zip archive: {err}"))?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|err| format!("Couldn't read zip entry: {err}"))?;
        if entry.is_dir() {
            continue;
        }
        let Some(enclosed) = entry.enclosed_name() else {
            continue;
        };
        if safe_matching_entry(&enclosed, binary_name) {
            let mut out = File::create(dest).map_err(|err| format!("Couldn't create {}: {err}", dest.display()))?;
            io::copy(&mut entry, &mut out).map_err(|err| format!("Couldn't extract {binary_name}: {err}"))?;
            out.flush().map_err(|err| format!("Couldn't flush {binary_name}: {err}"))?;
            return Ok(());
        }
    }
    Err(format!("Archive {} did not contain {binary_name}.", zip_path.display()))
}

/// Extract a single named regular-file binary (e.g. `dove`) from a `.tar.gz`
/// archive into `dest`, rejecting path traversal entries.
pub fn extract_tarball_binary(tar_gz_path: &Path, binary_name: &str, dest: &Path) -> Result<(), String> {
    let file = File::open(tar_gz_path).map_err(|err| format!("Couldn't open {}: {err}", tar_gz_path.display()))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);
    let entries = archive.entries().map_err(|err| format!("Couldn't read tarball: {err}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|err| format!("Couldn't read tarball entry: {err}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|err| format!("Invalid path in tarball: {err}"))?;
        if safe_matching_entry(&path, binary_name) {
            let mut out = File::create(dest).map_err(|err| format!("Couldn't create {}: {err}", dest.display()))?;
            io::copy(&mut entry, &mut out).map_err(|err| format!("Couldn't extract {binary_name}: {err}"))?;
            out.flush().map_err(|err| format!("Couldn't flush {binary_name}: {err}"))?;
            return Ok(());
        }
    }
    Err(format!("Tarball {} did not contain {binary_name}.", tar_gz_path.display()))
}

/// Replace `target` with `replacement` cleanly.
///
/// On Windows, a running executable cannot be overwritten directly, so `target`
/// is first moved aside to `<target>.old.<pid>` and rolled back if moving
/// `replacement` into place fails. On Unix, `fs::rename` replaces `target`
/// atomically.
pub fn atomic_swap_binary(replacement: &Path, target: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(replacement, perms).map_err(|err| format!("Couldn't mark update executable: {err}"))?;
        fs::rename(replacement, target).map_err(|err| format!("Couldn't replace {}: {err}", target.display()))?;
        Ok(())
    }
    #[cfg(windows)]
    {
        let backup = target.with_file_name(format!(
            "{}.old.{}",
            target.file_name().and_then(|n| n.to_str()).unwrap_or("dove.exe"),
            std::process::id()
        ));
        if backup.exists() {
            let _ = fs::remove_file(&backup);
        }
        fs::rename(target, &backup).map_err(|err| format!("Couldn't move current executable aside: {err}"))?;
        if let Err(err) = fs::rename(replacement, target) {
            let _ = fs::rename(&backup, target);
            return Err(format!("Couldn't put updated executable in place: {err}"));
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (replacement, target);
        Err("Binary replacement is not supported on this platform.".to_owned())
    }
}

/// Remove any leftover `dove.exe.old.*` backups created by an earlier in-place
/// update beside `exe`. Safe to call on startup on any platform.
pub fn cleanup_old_backups_beside(exe: &Path) {
    let Some(dir) = exe.parent() else { return };
    let Some(base) = exe.file_name().and_then(|n| n.to_str()) else { return };
    let prefix = format!("{base}.old.");
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_str().is_some_and(|s| s.starts_with(&prefix)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Apply `staged` and spawn the updated app (or installer). The caller should
/// quit the current Dove instance immediately upon `Ok(())`.
pub fn apply_and_relaunch(staged: &StagedUpdate) -> Result<(), String> {
    match &staged.kind {
        InstallKind::WindowsSetup { .. } => {
            let args = [OsString::from("/CLOSEAPPLICATIONS"), OsString::from("/NORESTART")];
            dove_os::process::launch_installer(&staged.staged_file, &args).map_err(|err| format!("Couldn't launch installer: {err}"))
        }
        InstallKind::WindowsZip { target_exe, .. } => {
            let parent = target_exe.parent().ok_or_else(|| "Couldn't locate install folder.".to_owned())?;
            let temp = parent.join(format!("dove.exe.new.{}", std::process::id()));
            extract_zip_binary(&staged.staged_file, "dove.exe", &temp)?;
            if let Err(err) = atomic_swap_binary(&temp, target_exe) {
                let _ = fs::remove_file(&temp);
                return Err(err);
            }
            relaunch_executable(target_exe)
        }
        InstallKind::MacAppZip { app_bundle, .. } => apply_macos_bundle(&staged.staged_file, app_bundle),
        InstallKind::LinuxAppImage { target, .. } => {
            let parent = target.parent().ok_or_else(|| "Couldn't locate AppImage folder.".to_owned())?;
            let temp = parent.join(format!(".dove-update-{}.AppImage", std::process::id()));
            fs::copy(&staged.staged_file, &temp).map_err(|err| format!("Couldn't stage AppImage: {err}"))?;
            if let Err(err) = atomic_swap_binary(&temp, target) {
                let _ = fs::remove_file(&temp);
                return Err(err);
            }
            relaunch_executable(target)
        }
        InstallKind::LinuxTarball { target_exe, .. } => {
            let parent = target_exe.parent().ok_or_else(|| "Couldn't locate install folder.".to_owned())?;
            let temp = parent.join(format!(".dove-update-{}", std::process::id()));
            extract_tarball_binary(&staged.staged_file, "dove", &temp)?;
            if let Err(err) = atomic_swap_binary(&temp, target_exe) {
                let _ = fs::remove_file(&temp);
                return Err(err);
            }
            relaunch_executable(target_exe)
        }
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_bundle(zip_path: &Path, app_bundle: &Path) -> Result<(), String> {
    let parent = app_bundle.parent().ok_or_else(|| "Couldn't locate Applications folder.".to_owned())?;
    let staging = parent.join(format!(".dove-update-stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|err| format!("Couldn't create staging folder: {err}"))?;

    let status = std::process::Command::new("/usr/bin/ditto")
        .args(["-xk"])
        .arg(zip_path)
        .arg(&staging)
        .status()
        .map_err(|err| format!("Couldn't run ditto to unpack update: {err}"))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&staging);
        return Err("Couldn't unpack the macOS update archive.".to_owned());
    }

    let extracted = find_app_bundle(&staging).ok_or_else(|| {
        let _ = fs::remove_dir_all(&staging);
        "The macOS update archive did not contain Dove.app.".to_owned()
    })?;
    if !extracted.join("Contents/MacOS/dove").is_file() {
        let _ = fs::remove_dir_all(&staging);
        return Err("The unpacked Dove.app is missing its executable.".to_owned());
    }

    let backup =
        parent.join(format!(".{}.old.{}", app_bundle.file_name().and_then(|n| n.to_str()).unwrap_or("Dove.app"), std::process::id()));
    let _ = fs::remove_dir_all(&backup);
    fs::rename(app_bundle, &backup).map_err(|err| {
        let _ = fs::remove_dir_all(&staging);
        format!("Couldn't move current Dove.app aside: {err}")
    })?;
    if let Err(err) = fs::rename(&extracted, app_bundle) {
        let _ = fs::rename(&backup, app_bundle);
        let _ = fs::remove_dir_all(&staging);
        return Err(format!("Couldn't install updated Dove.app: {err}"));
    }
    let _ = fs::remove_dir_all(&backup);
    let _ = fs::remove_dir_all(&staging);

    let mut command = std::process::Command::new("/bin/sh");
    command
        .args(["-c", r#"sleep 0.6; /usr/bin/open -n "$1""#, "_"])
        .arg(app_bundle)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    dove_os::spawn::detached(&mut command).map_err(|err| format!("Updated Dove.app, but couldn't relaunch: {err}"))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn find_app_bundle(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("app")) {
            return Some(path);
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn apply_macos_bundle(_zip_path: &Path, _app_bundle: &Path) -> Result<(), String> {
    Err("macOS bundle installation is only available on macOS.".to_owned())
}

fn relaunch_executable(exe: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", r#"sleep 0.6; exec "$1""#, "_"])
            .arg(exe)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        for var in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
            command.env_remove(var);
        }
        dove_os::spawn::detached(&mut command).map_err(|err| format!("Updated Dove, but couldn't relaunch: {err}"))?;
        Ok(())
    }
    #[cfg(windows)]
    {
        let mut command = std::process::Command::new(exe);
        command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        dove_os::spawn::detached(&mut command).map_err(|err| format!("Updated Dove, but couldn't relaunch: {err}"))?;
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = exe;
        Err("Automatic relaunch is not supported on this platform.".to_owned())
    }
}

/// Format downloaded byte progress like `"18.4 / 39.2 MB"` or `"18.4 MB"`.
pub fn format_bytes_progress(downloaded: u64, total: Option<u64>) -> String {
    let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
    match total {
        Some(total) if total > 0 => format!("{:.1} / {:.1} MB", mb(downloaded), mb(total)),
        _ => format!("{:.1} MB", mb(downloaded)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_assets(version: &str) -> Vec<ReleaseAsset> {
        let base = format!("https://github.com/doveide/dove/releases/download/v{version}");
        [
            format!("dove-{version}-x64-setup.exe"),
            format!("dove-{version}-x64.zip"),
            format!("dove-{version}-arm64.zip"),
            format!("dove-{version}-arm64.dmg"),
            format!("dove-{version}-linux-x86_64.AppImage"),
            format!("dove-{version}-linux-x86_64.tar.gz"),
            format!("dove-{version}-linux-aarch64.AppImage"),
            format!("dove-{version}-linux-aarch64.tar.gz"),
            "SHA256SUMS".to_owned(),
        ]
        .into_iter()
        .map(|name| ReleaseAsset { url: format!("{base}/{name}"), name, size: 50_000_000, digest: None })
        .collect()
    }

    #[test]
    fn plans_windows_setup_portable_and_arm64() {
        let assets = sample_assets("0.2.0");

        // Program Files Inno Setup install -> setup.exe
        let installed = InstallEnv {
            os: TargetOs::Windows,
            arch: TargetArch::X86_64,
            current_exe: PathBuf::from(r"C:\Program Files\dove\dove.exe"),
            appimage: None,
            dir_writable: false,
            has_uninstaller: true,
            in_target_dir: false,
        };
        assert!(matches!(
            plan_install("0.2.0", &assets, &installed),
            InstallPlan::Ready { kind: InstallKind::WindowsSetup { ref asset }, checksums: Some(_) }
                if asset.name == "dove-0.2.0-x64-setup.exe"
        ));

        // Portable / user-folder install -> x64.zip
        let portable = InstallEnv {
            os: TargetOs::Windows,
            arch: TargetArch::X86_64,
            current_exe: PathBuf::from(r"C:\Users\me\AppData\Local\Programs\dove\dove.exe"),
            appimage: None,
            dir_writable: true,
            has_uninstaller: false,
            in_target_dir: false,
        };
        assert!(matches!(
            plan_install("0.2.0", &assets, &portable),
            InstallPlan::Ready { kind: InstallKind::WindowsZip { ref asset, .. }, .. }
                if asset.name == "dove-0.2.0-x64.zip"
        ));

        // Windows arm64 without published arm64 asset -> clear Manual message
        let win_arm = InstallEnv { arch: TargetArch::Aarch64, ..installed };
        assert!(matches!(
            plan_install("0.2.0", &assets, &win_arm),
            InstallPlan::Manual { ref reason } if reason.contains("arm64")
        ));
    }

    #[test]
    fn plans_macos_bundle_read_only_dmg_and_unsupported_arch() {
        let assets = sample_assets("0.2.0");

        let writable_app = InstallEnv {
            os: TargetOs::MacOs,
            arch: TargetArch::Aarch64,
            current_exe: PathBuf::from("/Applications/Dove.app/Contents/MacOS/dove"),
            appimage: None,
            dir_writable: true,
            has_uninstaller: false,
            in_target_dir: false,
        };
        assert!(matches!(
            plan_install("0.2.0", &assets, &writable_app),
            InstallPlan::Ready { kind: InstallKind::MacAppZip { ref asset, ref app_bundle }, .. }
                if asset.name == "dove-0.2.0-arm64.zip" && app_bundle == Path::new("/Applications/Dove.app")
        ));

        let mounted_dmg = InstallEnv { current_exe: PathBuf::from("/Volumes/dove/Dove.app/Contents/MacOS/dove"), ..writable_app.clone() };
        assert!(matches!(
            plan_install("0.2.0", &assets, &mounted_dmg),
            InstallPlan::Manual { ref reason } if reason.contains("read-only")
        ));

        let intel_mac = InstallEnv { arch: TargetArch::X86_64, ..writable_app };
        assert!(matches!(
            plan_install("0.2.0", &assets, &intel_mac),
            InstallPlan::Manual { ref reason } if reason.contains("x86_64")
        ));
    }

    #[test]
    fn plans_linux_appimage_and_tarball_across_architectures() {
        let assets = sample_assets("0.2.0");

        for (arch, tag) in [(TargetArch::X86_64, "x86_64"), (TargetArch::Aarch64, "aarch64")] {
            let appimage = InstallEnv {
                os: TargetOs::Linux,
                arch,
                current_exe: PathBuf::from("/tmp/.mount_dove/usr/bin/dove"),
                appimage: Some(PathBuf::from("/home/me/Applications/Dove.AppImage")),
                dir_writable: true,
                has_uninstaller: false,
                in_target_dir: false,
            };
            assert!(matches!(
                plan_install("0.2.0", &assets, &appimage),
                InstallPlan::Ready { kind: InstallKind::LinuxAppImage { ref asset, .. }, .. }
                    if asset.name == format!("dove-0.2.0-linux-{tag}.AppImage")
            ));

            let tarball = InstallEnv {
                os: TargetOs::Linux,
                arch,
                current_exe: PathBuf::from("/home/me/.local/bin/dove"),
                appimage: None,
                dir_writable: true,
                has_uninstaller: false,
                in_target_dir: false,
            };
            assert!(matches!(
                plan_install("0.2.0", &assets, &tarball),
                InstallPlan::Ready { kind: InstallKind::LinuxTarball { ref asset, .. }, .. }
                    if asset.name == format!("dove-0.2.0-linux-{tag}.tar.gz")
            ));
        }

        let root_owned = InstallEnv {
            os: TargetOs::Linux,
            arch: TargetArch::X86_64,
            current_exe: PathBuf::from("/usr/bin/dove"),
            appimage: None,
            dir_writable: false,
            has_uninstaller: false,
            in_target_dir: false,
        };
        assert!(matches!(
            plan_install("0.2.0", &assets, &root_owned),
            InstallPlan::Manual { ref reason } if reason.contains("package manager")
        ));
    }

    #[test]
    fn local_cargo_build_never_self_updates() {
        let assets = sample_assets("0.2.0");
        assert!(is_cargo_target_exe(&PathBuf::from("repo").join("target").join("debug").join("dove")));
        assert!(is_cargo_target_exe(&PathBuf::from("repo").join("target").join("release").join("dove.exe")));
        assert!(is_cargo_target_exe(&PathBuf::from("repo").join("target").join("profiling").join("dove")));
        assert!(!is_cargo_target_exe(&PathBuf::from("Applications").join("Dove.app").join("Contents").join("MacOS").join("dove")));

        let env = InstallEnv {
            os: TargetOs::Linux,
            arch: TargetArch::X86_64,
            current_exe: PathBuf::from("/repo/target/release/dove"),
            appimage: None,
            dir_writable: true,
            has_uninstaller: false,
            in_target_dir: true,
        };
        assert!(matches!(
            plan_install("0.2.0", &assets, &env),
            InstallPlan::Manual { ref reason } if reason.contains("local Cargo build")
        ));
    }

    #[test]
    fn parses_sha256sums_and_falls_back_to_asset_digest() {
        let hash_a = "8b747875b66c4ee72f541b601c338478fec59d30b9e85c338e2a7d68f7c1db8c";
        let hash_b = "ceffd827a0e5a7fb753c4689ed366c3046e31091228b805abf054a5590c73db3";
        let sums = format!("{hash_a}  dove-0.2.0-x64-setup.exe\n{hash_b} *./dove-0.2.0-x64.zip\n");

        assert_eq!(parse_sha256sums(&sums, "dove-0.2.0-x64-setup.exe").as_deref(), Some(hash_a));
        assert_eq!(parse_sha256sums(&sums, "dove-0.2.0-x64.zip").as_deref(), Some(hash_b));
        assert_eq!(parse_sha256sums(&sums, "missing.zip"), None);

        let asset_with_digest = ReleaseAsset {
            name: "dove-0.2.0-arm64.zip".to_owned(),
            url: "https://github.com/doveide/dove/releases/download/v0.2.0/dove-0.2.0-arm64.zip".to_owned(),
            size: 100,
            digest: Some(format!("sha256:{}", hash_b.to_ascii_uppercase())),
        };
        assert_eq!(expected_sha256(&asset_with_digest, Some(&sums)).as_deref(), Some(hash_b));
        assert_eq!(expected_sha256(&ReleaseAsset { digest: Some("sha256:not-a-valid-hash".into()), ..asset_with_digest }, None), None);
    }

    #[test]
    fn extracts_zip_and_tarball_safely_and_swaps_binary() {
        let dir = std::env::temp_dir().join(format!("dove-updater-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. Zip extraction skips traversal entries and extracts dove.exe.
        let zip_path = dir.join("release.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("../evil/dove.exe", options).unwrap();
            zip.write_all(b"evil").unwrap();
            zip.start_file("dove-0.2.0/dove.exe", options).unwrap();
            zip.write_all(b"good-exe").unwrap();
            zip.finish().unwrap();
        }
        let extracted_zip = dir.join("extracted.exe");
        extract_zip_binary(&zip_path, "dove.exe", &extracted_zip).unwrap();
        assert_eq!(fs::read(&extracted_zip).unwrap(), b"good-exe");

        // 2. Tarball extraction skips directories and extracts regular `dove` file.
        let tar_path = dir.join("release.tar.gz");
        {
            let file = File::create(&tar_path).unwrap();
            let gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(gz);
            let data = b"good-linux-bin";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, "dove-0.2.0/bin/dove", &data[..]).unwrap();
            builder.finish().unwrap();
        }
        let extracted_tar = dir.join("extracted-dove");
        extract_tarball_binary(&tar_path, "dove", &extracted_tar).unwrap();
        assert_eq!(fs::read(&extracted_tar).unwrap(), b"good-linux-bin");

        // 3. Atomic swap replaces target and cleanup removes leftover `.old.*` backups.
        let target = dir.join("dove.exe");
        fs::write(&target, b"old-exe").unwrap();
        atomic_swap_binary(&extracted_zip, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"good-exe");
        cleanup_old_backups_beside(&target);
        let leftovers: Vec<_> =
            fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_str().is_some_and(|n| n.contains(".old."))).collect();
        assert!(leftovers.is_empty(), "old backup files should be cleaned up");

        let _ = fs::remove_dir_all(&dir);
    }
}
