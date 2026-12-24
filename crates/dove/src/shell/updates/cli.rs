//! `dove update` CLI subcommand: updates Dove directly from a terminal without
//! launching the GUI.
//!
//! - Release installs (or `--release`) check GitHub Releases, download the
//!   matching OS/arch package, verify its SHA-256 against `SHA256SUMS` /
//!   GitHub's asset digest, and apply it cleanly in place.
//! - Source builds installed with `make install` / `cargo xtask install`
//!   (recorded in `.xtask-source`, or explicitly requested via `--source`)
//!   check or rebuild via `cargo xtask update`.

use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use crate::{
    pages::flows::add::{fetch_text, github_api},
    projects::instance::UpdateCliArgs,
};

use super::{
    COMMIT, RELEASES, REPOSITORY, VERSION, build_meta, compare_version, display_commit,
    install::{self, ApplyOutcome, InstallEnv, InstallPlan, TargetOs},
    parse_release, valid_commit,
};

/// Where `dove update` should obtain updates from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateSource {
    /// Local git checkout installed via `make install` / `cargo xtask install`.
    SourceCheckout(PathBuf),
    /// Published GitHub Releases for `doveide/dove`.
    GitHubRelease,
}

fn print_usage() {
    println!(
        "\
dove {VERSION} — update Dove from the command line

Usage:
  dove update [options]

Options:
  -c, --check           Check whether a newer version or commit is available without installing
      --release         Update from published GitHub Releases (even on a `make install` build)
      --source [DIR]    Pull and rebuild from a local Dove git checkout via `cargo xtask update`
      --relaunch        Launch Dove after applying the update
  -h, --help            Show this message"
    );
}

/// Decide whether `dove update` should pull/rebuild from a source checkout or
/// download a published GitHub Release.
pub fn decide_update_source(args: &UpdateCliArgs, exe: &Path, cwd: Option<&Path>) -> Result<UpdateSource, String> {
    if args.force_release {
        return Ok(UpdateSource::GitHubRelease);
    }
    if args.force_source {
        if let Some(dir) = &args.source_dir {
            let resolved = if dir.is_absolute() {
                dir.clone()
            } else if let Some(base) = cwd {
                base.join(dir)
            } else {
                dir.clone()
            };
            if install::is_dove_source_checkout(&resolved) {
                return Ok(UpdateSource::SourceCheckout(resolved));
            }
            return Err(format!("{} is not a Dove source checkout (expected Cargo.toml and crates/xtask/Cargo.toml).", resolved.display()));
        }
        if let Some(repo) = install::find_xtask_source_for(exe)
            .or_else(|| install::find_cargo_repo_root_for(exe))
            .or_else(|| cwd.filter(|dir| install::is_dove_source_checkout(dir)).map(Path::to_path_buf))
        {
            return Ok(UpdateSource::SourceCheckout(repo));
        }
        return Err("Could not locate a Dove source checkout. Pass --source <DIR> pointing to your dove repository.".to_owned());
    }
    if let Some(repo) = install::find_xtask_source_for(exe).or_else(|| install::find_cargo_repo_root_for(exe)) {
        return Ok(UpdateSource::SourceCheckout(repo));
    }
    Ok(UpdateSource::GitHubRelease)
}

fn same_path_loose(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    #[cfg(target_os = "windows")]
    if a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()) {
        return true;
    }
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(ca), Ok(cb)) if ca == cb)
}

/// Extra `--prefix` / `--app-dir` arguments needed for `cargo xtask update` to
/// overwrite `exe` when it was installed to a non-default location.
pub fn xtask_target_args(exe: &Path, os: TargetOs, default_dir: Option<&Path>) -> Vec<OsString> {
    if install::is_cargo_target_exe(exe) {
        return Vec::new();
    }
    match os {
        TargetOs::Windows => {
            let Some(dir) = exe.parent() else {
                return Vec::new();
            };
            if default_dir.is_some_and(|def| same_path_loose(dir, def)) {
                return Vec::new();
            }
            vec![OsString::from("--prefix"), dir.as_os_str().to_owned()]
        }
        TargetOs::Linux => {
            let Some(bin) = exe.parent() else {
                return Vec::new();
            };
            if !bin.file_name().is_some_and(|name| name == "bin") {
                return Vec::new();
            }
            let Some(prefix) = bin.parent() else {
                return Vec::new();
            };
            if default_dir.is_some_and(|def| same_path_loose(prefix, def)) {
                return Vec::new();
            }
            vec![OsString::from("--prefix"), prefix.as_os_str().to_owned()]
        }
        TargetOs::MacOs => {
            let Some(bundle) = install::enclosing_app_bundle(exe) else {
                return Vec::new();
            };
            let Some(app_dir) = bundle.parent() else {
                return Vec::new();
            };
            // Always pass `--app-dir` when installed outside `/Applications` (including
            // `~/Applications`) so `xtask` updates this exact bundle rather than creating
            // a duplicate in `/Applications` when `/Applications` is writable.
            if app_dir == Path::new("/Applications") {
                return Vec::new();
            }
            vec![OsString::from("--app-dir"), app_dir.as_os_str().to_owned()]
        }
        TargetOs::Other => Vec::new(),
    }
}

fn default_install_root(os: TargetOs) -> Option<PathBuf> {
    match os {
        TargetOs::Windows => env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| dove_os::paths::home_dir().map(|home| home.join("AppData").join("Local")))
            .map(|local| local.join("Programs").join("dove")),
        TargetOs::Linux => dove_os::paths::home_dir().map(|home| home.join(".local")),
        TargetOs::MacOs => dove_os::paths::home_dir().map(|home| home.join("Applications")),
        TargetOs::Other => None,
    }
}

/// Entry point for `dove update [...]`. Returns the process exit code.
pub fn run(args: UpdateCliArgs) -> i32 {
    dove_os::process::attach_parent_console();
    let code = run_inner(args);
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    code
}

fn run_inner(args: UpdateCliArgs) -> i32 {
    if args.help {
        print_usage();
        return 0;
    }

    let current_exe = env::current_exe().map(|p| crate::workspace::dunce_canonical(&p)).unwrap_or_default();
    let cwd = env::current_dir().ok();
    let source = match decide_update_source(&args, &current_exe, cwd.as_deref()) {
        Ok(source) => source,
        Err(err) => {
            eprintln!("dove update: {err}");
            return 1;
        }
    };

    match source {
        UpdateSource::SourceCheckout(repo) => {
            if args.check {
                run_source_check(&repo)
            } else {
                run_source_update(&repo, &current_exe, args.relaunch)
            }
        }
        UpdateSource::GitHubRelease => {
            let env = InstallEnv::current();
            let api = github_api();
            let mut stdout = io::stdout();
            let mut stderr = io::stderr();
            run_release_update_with(&args, &env, VERSION, &api, None, &mut stdout, &mut stderr)
        }
    }
}

fn git_output(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output =
        Command::new("git").args(args).current_dir(repo).output().map_err(|err| format!("running git {}: {err}", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() { format!("git {} exited with {}", args.join(" "), output.status) } else { stderr });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn run_source_check(repo: &Path) -> i32 {
    match build_meta() {
        Some(meta) => println!("Dove {VERSION} ({meta})"),
        None => println!("Dove {VERSION}"),
    }
    println!("Source checkout: {}", repo.display());
    println!("Fetching latest commits...");
    let _ = io::stdout().flush();

    if let Err(err) = git_output(repo, &["fetch", "--quiet"]) {
        eprintln!("dove update: couldn't fetch upstream commits: {err}");
        return 1;
    }

    let head_full = git_output(repo, &["rev-parse", "HEAD"]).unwrap_or_default();
    let head_short = git_output(repo, &["rev-parse", "--short=8", "HEAD"]).unwrap_or_default();

    let behind = git_output(repo, &["rev-list", "--count", "HEAD..@{u}"]).ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    if behind > 0 {
        let upstream_summary = git_output(repo, &["log", "-1", "--format=%h %s", "@{u}"]).unwrap_or_default();
        if upstream_summary.is_empty() {
            println!("Update available: {behind} new commit(s) upstream.");
        } else {
            println!("Update available: {behind} new commit(s) upstream ({upstream_summary}).");
        }
        println!("Run `dove update` to pull and rebuild (or `dove update --release` to switch to GitHub Releases).");
        return 0;
    }

    if let Some(installed) = valid_commit(COMMIT)
        && !head_full.is_empty()
        && installed != head_full
    {
        println!(
            "Local checkout is at {} (this binary was built from {}). Run `dove update` to rebuild and install.",
            head_short,
            display_commit(installed)
        );
        return 0;
    }

    if head_short.is_empty() {
        println!("Dove {VERSION} is up to date.");
    } else {
        println!("Dove {VERSION} is up to date ({head_short}).");
    }
    0
}

fn run_source_update(repo: &Path, current_exe: &Path, relaunch: bool) -> i32 {
    println!("Updating Dove from source checkout: {}", repo.display());
    let _ = io::stdout().flush();

    let os = TargetOs::current();
    let default_dir = default_install_root(os);
    let extra_args = xtask_target_args(current_exe, os, default_dir.as_deref());

    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.current_dir(repo).env("DOVE_UPDATE_SELF", "1").args(["xtask", "update"]).args(&extra_args);
    match cmd.status() {
        Ok(status) if status.success() => {
            if relaunch && let Err(err) = relaunch_after_source_update(current_exe) {
                eprintln!("dove update: {err}");
                return 1;
            }
            0
        }
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            eprintln!("dove update: couldn't run `cargo xtask update`: {err}");
            1
        }
    }
}

fn relaunch_after_source_update(exe: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if let Some(bundle) = install::enclosing_app_bundle(exe) {
        return install::relaunch_macos_bundle(&bundle);
    }
    install::relaunch_executable(exe)
}

pub(crate) fn run_release_update_with(
    args: &UpdateCliArgs,
    env: &InstallEnv,
    current_version: &str,
    api_base: &str,
    staging_override: Option<&Path>,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> i32 {
    let _ = writeln!(out, "Checking for Dove updates (current: {current_version})...");
    let _ = out.flush();

    let url = format!("{api_base}/repos/{REPOSITORY}/releases/latest");
    let body = match fetch_text(&url) {
        Ok(body) => body,
        Err(err) => {
            let _ = writeln!(err_out, "dove update: couldn't check for updates: {err}");
            return 1;
        }
    };
    let Some(info) = parse_release(&body) else {
        let _ = writeln!(err_out, "dove update: couldn't read Dove's latest release from GitHub.");
        return 1;
    };
    let Some(ordering) = compare_version(current_version, &info.version) else {
        let _ = writeln!(err_out, "dove update: couldn't compare versions ({current_version} vs {}).", info.version);
        return 1;
    };

    if ordering != std::cmp::Ordering::Less {
        let _ = writeln!(out, "Dove {current_version} is already up to date.");
        return 0;
    }

    let release_url = info.url.clone().unwrap_or_else(|| format!("{RELEASES}/tag/v{}", info.version));
    let _ = writeln!(out, "Dove {} is available (currently {current_version}).", info.version);
    if args.check {
        let _ = writeln!(out, "Release: {release_url}");
        let _ = writeln!(out, "Run `dove update` to install.");
        return 0;
    }

    let plan = install::plan_install(&info.version, &info.assets, env);
    let (kind, checksums) = match plan {
        InstallPlan::Ready { kind, checksums } => (kind, checksums),
        InstallPlan::Manual { reason } => {
            let _ = writeln!(err_out, "dove update: {reason}");
            let _ = writeln!(err_out, "Release: {release_url}");
            return 1;
        }
    };

    let asset_name = kind.asset().name.clone();
    let _ = writeln!(out, "Downloading {asset_name}...");
    let _ = out.flush();

    let cancel = AtomicBool::new(false);
    let mut last_bucket = 0u64;
    let mut last_print = Instant::now();
    let mut on_progress = |downloaded: u64, total: Option<u64>| {
        let should_print = match total {
            Some(total) if total > 0 => {
                let pct = ((downloaded as f64 / total as f64).clamp(0.0, 1.0) * 100.0) as u64;
                let bucket = pct / 20;
                if bucket > last_bucket || downloaded >= total {
                    last_bucket = bucket;
                    true
                } else {
                    false
                }
            }
            _ => last_print.elapsed() >= Duration::from_secs(1),
        };
        if should_print {
            last_print = Instant::now();
            let progress = install::format_bytes_progress(downloaded, total);
            match total.filter(|&n| n > 0) {
                Some(total) => {
                    let pct = ((downloaded as f64 / total as f64).clamp(0.0, 1.0) * 100.0) as u64;
                    let _ = writeln!(out, "  {progress} ({pct}%)");
                }
                None => {
                    let _ = writeln!(out, "  {progress}");
                }
            }
            let _ = out.flush();
        }
    };

    let staged = match staging_override {
        Some(dir) => install::download_and_stage_into(dir, &info.version, &kind, checksums.as_ref(), &cancel, &mut on_progress),
        None => install::download_and_stage(&info.version, &kind, checksums.as_ref(), &cancel, &mut on_progress),
    };
    let staged = match staged {
        Ok(staged) => staged,
        Err(err) => {
            let _ = writeln!(err_out, "dove update: {err}");
            return 1;
        }
    };

    let _ = writeln!(out, "Verified SHA-256 for {asset_name}.");
    let _ = out.flush();

    match install::apply_staged_package(&staged, args.relaunch) {
        Ok(ApplyOutcome::LaunchedInstaller) => {
            let _ = writeln!(out, "Launched Dove {} installer. Follow the installer prompt to finish updating.", info.version);
            0
        }
        Ok(ApplyOutcome::ReplacedInPlace) => {
            let _ = writeln!(out, "Updated Dove to {}.", info.version);
            if !args.relaunch && crate::projects::instance::is_running() {
                let _ = writeln!(out, "Note: Dove is currently running. Restart Dove to use the new version.");
            }
            0
        }
        Err(err) => {
            let _ = writeln!(err_out, "dove update: {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        fs,
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::atomic::{AtomicU64, Ordering},
    };

    use sha2::{Digest, Sha256};

    use super::*;
    use crate::shell::updates::install::TargetArch;

    static NONCE: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dove-cli-update-{tag}-{}-{}", std::process::id(), NONCE.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_fake_repo(dir: &Path) {
        fs::create_dir_all(dir.join("crates/xtask")).unwrap();
        fs::write(dir.join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(dir.join("crates/xtask/Cargo.toml"), "[package]\n").unwrap();
    }

    #[test]
    fn decides_between_source_checkout_and_github_release() {
        let root = temp_dir("decide");
        let repo = root.join("repo");
        make_fake_repo(&repo);
        let install_dir = root.join("installed");
        fs::create_dir_all(&install_dir).unwrap();
        let exe = install_dir.join("dove.exe");
        fs::write(&exe, b"bin").unwrap();

        // Without `.xtask-source` -> defaults to GitHub Releases.
        assert_eq!(decide_update_source(&UpdateCliArgs::default(), &exe, None).unwrap(), UpdateSource::GitHubRelease);

        // With `.xtask-source` -> defaults to source checkout.
        fs::write(install_dir.join(".xtask-source"), format!("{}\n", repo.display())).unwrap();
        assert_eq!(decide_update_source(&UpdateCliArgs::default(), &exe, None).unwrap(), UpdateSource::SourceCheckout(repo.clone()));

        // `--release` forces GitHub Releases even when `.xtask-source` exists.
        assert_eq!(
            decide_update_source(&UpdateCliArgs { force_release: true, ..UpdateCliArgs::default() }, &exe, None).unwrap(),
            UpdateSource::GitHubRelease
        );

        // `--source <dir>` validates and uses explicit checkout.
        assert_eq!(
            decide_update_source(
                &UpdateCliArgs { force_source: true, source_dir: Some(repo.clone()), ..UpdateCliArgs::default() },
                &exe,
                None
            )
            .unwrap(),
            UpdateSource::SourceCheckout(repo.clone())
        );

        // Invalid `--source` fails clearly.
        let bad = root.join("not-a-repo");
        fs::create_dir_all(&bad).unwrap();
        assert!(
            decide_update_source(&UpdateCliArgs { force_source: true, source_dir: Some(bad), ..UpdateCliArgs::default() }, &exe, None)
                .is_err()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn xtask_target_args_preserve_custom_install_locations() {
        let default_win = PathBuf::from("AppData").join("Local").join("Programs").join("dove");
        assert!(xtask_target_args(&default_win.join("dove.exe"), TargetOs::Windows, Some(&default_win)).is_empty());
        let custom_win = PathBuf::from("tools").join("dove");
        assert_eq!(
            xtask_target_args(&custom_win.join("dove.exe"), TargetOs::Windows, Some(&default_win)),
            vec![OsString::from("--prefix"), custom_win.into_os_string()]
        );
        // Cargo target builds never pass --prefix.
        let cargo_win = PathBuf::from("repo").join("target").join("release").join("dove.exe");
        assert!(xtask_target_args(&cargo_win, TargetOs::Windows, Some(&default_win)).is_empty());

        let default_linux = PathBuf::from("/home/me/.local");
        assert!(xtask_target_args(Path::new("/home/me/.local/bin/dove"), TargetOs::Linux, Some(&default_linux)).is_empty());
        assert_eq!(
            xtask_target_args(Path::new("/opt/custom/bin/dove"), TargetOs::Linux, Some(&default_linux)),
            vec![OsString::from("--prefix"), OsString::from("/opt/custom")]
        );

        let default_mac = PathBuf::from("/Users/me/Applications");
        assert!(xtask_target_args(Path::new("/Applications/dove.app/Contents/MacOS/dove"), TargetOs::MacOs, Some(&default_mac)).is_empty());
        assert_eq!(
            xtask_target_args(Path::new("/Users/me/Applications/dove.app/Contents/MacOS/dove"), TargetOs::MacOs, Some(&default_mac)),
            vec![OsString::from("--app-dir"), OsString::from("/Users/me/Applications")]
        );
        assert_eq!(
            xtask_target_args(Path::new("/tmp/Apps/dove.app/Contents/MacOS/dove"), TargetOs::MacOs, Some(&default_mac)),
            vec![OsString::from("--app-dir"), OsString::from("/tmp/Apps")]
        );
    }

    fn serve_routes(routes: HashMap<String, Vec<u8>>) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming().take(routes.len() + 8) {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() {
                    continue;
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("").to_owned();
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                        break;
                    }
                }
                if path == "/__stop" {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    break;
                }
                if let Some(body) = routes.get(&path) {
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
                let _ = stream.flush();
            }
        });
        (base, handle)
    }

    fn hex_sha256(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn cli_release_update_checks_downloads_verifies_and_replaces_binary() {
        // `parse_release` allows local mock download URLs when `DOVE_AUTOMATION=1` and `DOVE_GITHUB_API` match.
        // We test `--check`, up-to-date, and full WindowsZip/LinuxTarball in-place apply without touching real Dove data.
        let dir = temp_dir("e2e");
        let staging = dir.join("staging");
        fs::create_dir_all(&staging).unwrap();

        let (asset_name, archive_bytes, target_name, expected_new_bytes, os) = if cfg!(windows) {
            let mut buf = io::Cursor::new(Vec::new());
            {
                let mut zip = zip::ZipWriter::new(&mut buf);
                zip.start_file("dove-0.2.0/dove.exe", zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(b"new-dove-0.2.0").unwrap();
                zip.finish().unwrap();
            }
            ("dove-0.2.0-x64.zip", buf.into_inner(), "dove.exe", b"new-dove-0.2.0".to_vec(), TargetOs::Windows)
        } else {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            {
                let mut builder = tar::Builder::new(&mut gz);
                let data = b"#!/bin/sh\necho new-dove-0.2.0\n";
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder.append_data(&mut header, "dove-0.2.0/bin/dove", &data[..]).unwrap();
                builder.finish().unwrap();
            }
            let bytes = gz.finish().unwrap();
            ("dove-0.2.0-linux-x86_64.tar.gz", bytes, "dove", b"#!/bin/sh\necho new-dove-0.2.0\n".to_vec(), TargetOs::Linux)
        };

        let sha = hex_sha256(&archive_bytes);
        let sums = format!("{sha}  {asset_name}\n").into_bytes();

        let target_exe = dir.join(target_name);
        fs::write(&target_exe, b"old-dove-0.1.4").unwrap();

        let mut routes = HashMap::new();
        routes.insert("/SHA256SUMS".to_owned(), sums);
        routes.insert(format!("/{asset_name}"), archive_bytes.clone());
        let (base, server) = serve_routes(routes);

        // Check `parse_release` + `run_release_update_with` directly via a second server that embeds `base` in JSON.
        let release_json = serde_json::json!({
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/doveide/dove/releases/tag/v0.2.0",
            "assets": [
                {
                    "name": asset_name,
                    "size": archive_bytes.len(),
                    "digest": format!("sha256:{sha}"),
                    "browser_download_url": format!("{base}/{asset_name}")
                },
                {
                    "name": "SHA256SUMS",
                    "size": 100,
                    "browser_download_url": format!("{base}/SHA256SUMS")
                }
            ]
        })
        .to_string()
        .into_bytes();

        let mut api_routes = HashMap::new();
        api_routes.insert(format!("/repos/{REPOSITORY}/releases/latest"), release_json);
        let (api_base, api_server) = serve_routes(api_routes);

        let install_env = InstallEnv {
            os,
            arch: TargetArch::X86_64,
            current_exe: target_exe.clone(),
            appimage: None,
            dir_writable: true,
            has_uninstaller: false,
            in_target_dir: false,
        };

        // 1. Up-to-date check returns 0 without modifying disk.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_release_update_with(
            &UpdateCliArgs { check: true, ..UpdateCliArgs::default() },
            &install_env,
            "0.2.0",
            &api_base,
            Some(&staging),
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
        assert!(String::from_utf8_lossy(&out).contains("already up to date"));

        // 2. `--check` when newer prints availability without replacing target.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_release_update_with(
            &UpdateCliArgs { check: true, ..UpdateCliArgs::default() },
            &install_env,
            "0.1.4",
            &api_base,
            Some(&staging),
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
        assert!(String::from_utf8_lossy(&out).contains("0.2.0 is available"));
        assert_eq!(fs::read(&target_exe).unwrap(), b"old-dove-0.1.4");

        // 3. Direct staged apply using verified asset replaces the target executable in place.
        let kind = match os {
            TargetOs::Windows => install::InstallKind::WindowsZip {
                asset: install::ReleaseAsset {
                    name: asset_name.to_owned(),
                    url: format!("{base}/{asset_name}"),
                    size: archive_bytes.len() as u64,
                    digest: Some(format!("sha256:{sha}")),
                },
                target_exe: target_exe.clone(),
            },
            _ => install::InstallKind::LinuxTarball {
                asset: install::ReleaseAsset {
                    name: asset_name.to_owned(),
                    url: format!("{base}/{asset_name}"),
                    size: archive_bytes.len() as u64,
                    digest: Some(format!("sha256:{sha}")),
                },
                target_exe: target_exe.clone(),
            },
        };
        let sums_asset = install::ReleaseAsset { name: "SHA256SUMS".to_owned(), url: format!("{base}/SHA256SUMS"), size: 0, digest: None };
        let cancel = AtomicBool::new(false);
        let staged = install::download_and_stage_into(&staging, "0.2.0", &kind, Some(&sums_asset), &cancel, |_, _| {}).unwrap();
        let outcome = install::apply_staged_package(&staged, false).unwrap();
        assert_eq!(outcome, ApplyOutcome::ReplacedInPlace);
        assert_eq!(fs::read(&target_exe).unwrap(), expected_new_bytes);

        let _ = ureq::get(&format!("{base}/__stop")).call();
        let _ = ureq::get(&format!("{api_base}/__stop")).call();
        let _ = server.join();
        let _ = api_server.join();
        let _ = fs::remove_dir_all(&dir);
    }
}
