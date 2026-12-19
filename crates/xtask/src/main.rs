//! Cross-platform local build, install, update, and uninstall tasks for dove.
//!
//! Run directly with `cargo xtask <command>` on macOS, Linux, and Windows, or
//! via the root `Makefile` (`make install`, `make update`, `make uninstall`).
//! Pure `std` with zero external crate dependencies so `xtask` builds in under
//! a second on every platform.

use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
    process::{Command, ExitCode},
};

#[cfg(target_os = "linux")]
const ICON_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Install,
    Update,
    Uninstall,
    Help,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Options {
    prefix: Option<PathBuf>,
    app_dir: Option<PathBuf>,
    binary: Option<PathBuf>,
    debug: bool,
    native: bool,
    with_cli: bool,
    dry_run: bool,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match parse_args(&args) {
        Ok((Action::Help, _)) => {
            print_help();
            ExitCode::SUCCESS
        }
        Ok((action, opts)) => match run(action, &opts) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("xtask: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("xtask: {err}\n");
            print_help();
            ExitCode::from(2)
        }
    }
}

fn print_help() {
    println!(
        "\
dove local install helper (macOS, Linux, Windows)

Usage:
  cargo xtask install [options]      Build dove and install it on this machine
  cargo xtask update [options]       git pull --ff-only, then build and install
  cargo xtask uninstall [options]    Remove the local install (keeps user data)
  cargo xtask help                   Show this message

Options:
  --prefix <dir>     Install prefix (Linux: default ~/.local; macOS: CLI bin
                     prefix; Windows: install dir, default %LOCALAPPDATA%\\Programs\\dove)
  --app-dir <dir>    macOS .app directory (default /Applications if writable,
                     else ~/Applications)
  --binary <path>    Install an already-built dove binary without rebuilding
  --debug            Build the debug profile instead of --release
  --native           Build transcribe.cpp with GGML_NATIVE=ON for this CPU
  --with-cli         Also build and install dove-ctl and flock
  --dry-run          Print what would happen without modifying files

Environment overrides:
  DOVE_PREFIX        Same as --prefix
  DOVE_APP_DIR       Same as --app-dir (macOS)
  MACOS_SIGNING_IDENTITY / MACOS_SELF_SIGNED_IDENTITY (macOS codesigning)

Make shortcuts (macOS / Linux):
  make install       make update       make uninstall
  make install PREFIX=~/.local APP_DIR=~/Applications NATIVE=1 WITH_CLI=1"
    );
}

fn parse_args(args: &[String]) -> Result<(Action, Options), String> {
    let mut iter = args.iter().peekable();
    let action = match iter.next().map(String::as_str) {
        None | Some("help" | "-h" | "--help") => return Ok((Action::Help, Options::default())),
        Some("install") => Action::Install,
        Some("update") => Action::Update,
        Some("uninstall") => Action::Uninstall,
        Some(other) => return Err(format!("unknown command {other:?}")),
    };

    let mut opts = Options { prefix: env_abs_path("DOVE_PREFIX")?, app_dir: env_abs_path("DOVE_APP_DIR")?, ..Options::default() };

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok((Action::Help, opts)),
            "--debug" => opts.debug = true,
            "--native" => opts.native = true,
            "--with-cli" => opts.with_cli = true,
            "--dry-run" => opts.dry_run = true,
            "--prefix" => {
                let value = iter.next().ok_or("--prefix requires a path")?;
                opts.prefix = Some(parse_path_arg("--prefix", value)?);
            }
            "--app-dir" => {
                let value = iter.next().ok_or("--app-dir requires a path")?;
                opts.app_dir = Some(parse_path_arg("--app-dir", value)?);
            }
            "--binary" => {
                let value = iter.next().ok_or("--binary requires a path")?;
                opts.binary = Some(parse_path_arg("--binary", value)?);
            }
            other if other.starts_with("--prefix=") => {
                opts.prefix = Some(parse_path_arg("--prefix", &other["--prefix=".len()..])?);
            }
            other if other.starts_with("--app-dir=") => {
                opts.app_dir = Some(parse_path_arg("--app-dir", &other["--app-dir=".len()..])?);
            }
            other if other.starts_with("--binary=") => {
                opts.binary = Some(parse_path_arg("--binary", &other["--binary=".len()..])?);
            }
            other => return Err(format!("unknown option {other:?}")),
        }
    }
    Ok((action, opts))
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn env_abs_path(name: &str) -> Result<Option<PathBuf>, String> {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(Some(parse_path_arg(name, &value)?)),
        _ => Ok(None),
    }
}

fn parse_path_arg(flag: &str, raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err(format!("{flag} requires a non-empty path"));
    }
    let expanded = if raw == "~" {
        home_dir()?
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        home_dir()?.join(rest)
    } else {
        PathBuf::from(raw)
    };
    let abs = if expanded.is_absolute() {
        expanded
    } else {
        env::current_dir().map_err(|err| format!("reading current directory: {err}"))?.join(expanded)
    };
    Ok(normalize_lexical(&abs))
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn write_manifest(path: &Path, cli_bins: &[&str]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("mkdir {}: {err}", parent.display()))?;
    }
    let mut body = String::new();
    for name in cli_bins {
        body.push_str(name);
        body.push('\n');
    }
    fs::write(path, body).map_err(|err| format!("writing {}: {err}", path.display()))
}

fn read_manifest(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .map(|text| text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn remove_file_if_exists(path: &Path) -> Result<bool, String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("removing {}: {err}", path.display())),
    }
}

fn repo_root() -> Result<PathBuf, String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("cannot find repository root from {}", manifest_dir.display()))
}

fn workspace_version(root: &Path) -> Result<String, String> {
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).map_err(|err| format!("reading Cargo.toml: {err}"))?;
    parse_workspace_version(&cargo_toml).ok_or_else(|| "could not find [workspace.package] version in Cargo.toml".to_owned())
}

fn parse_workspace_version(cargo_toml: &str) -> Option<String> {
    let mut in_workspace_pkg = false;
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_workspace_pkg = trimmed == "[workspace.package]";
            continue;
        }
        if in_workspace_pkg && let Some(rest) = trimmed.strip_prefix("version") {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let value = rest.trim().trim_matches('"');
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

fn run(action: Action, opts: &Options) -> Result<(), String> {
    let root = repo_root()?;
    #[cfg(target_os = "windows")]
    if !opts.dry_run && action != Action::Help {
        sweep_current_exe_old_copies();
    }
    match action {
        Action::Help => {
            print_help();
            Ok(())
        }
        Action::Update => {
            git_pull_ff_only(&root, opts.dry_run)?;
            if opts.dry_run {
                install(&root, opts)
            } else {
                // Re-invoke `cargo xtask install` so any changes to `crates/xtask`
                // pulled above take effect for this build and install.
                reexec_install(&root, opts)
            }
        }
        Action::Install => install(&root, opts),
        Action::Uninstall => uninstall(opts),
    }
}

fn format_dirty_files(lines: &[&str]) -> String {
    const LIMIT: usize = 10;
    let mut out = String::new();
    for line in lines.iter().take(LIMIT) {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
    }
    if lines.len() > LIMIT {
        out.push_str(&format!("  ... (+{} more)\n", lines.len() - LIMIT));
    }
    out.trim_end_matches('\n').to_owned()
}

fn install_args(opts: &Options) -> Vec<OsString> {
    let mut args = vec![OsString::from("install")];
    if let Some(prefix) = &opts.prefix {
        args.push(OsString::from("--prefix"));
        args.push(prefix.as_os_str().to_owned());
    }
    if let Some(app_dir) = &opts.app_dir {
        args.push(OsString::from("--app-dir"));
        args.push(app_dir.as_os_str().to_owned());
    }
    if let Some(binary) = &opts.binary {
        args.push(OsString::from("--binary"));
        args.push(binary.as_os_str().to_owned());
    }
    if opts.debug {
        args.push(OsString::from("--debug"));
    }
    if opts.native {
        args.push(OsString::from("--native"));
    }
    if opts.with_cli {
        args.push(OsString::from("--with-cli"));
    }
    if opts.dry_run {
        args.push(OsString::from("--dry-run"));
    }
    args
}

fn reexec_install(root: &Path, opts: &Options) -> Result<(), String> {
    // On Windows the OS locks the running `target\debug\xtask.exe`, so Cargo
    // fails with `Access is denied` when `git pull` updated `crates/xtask` and
    // Cargo needs to overwrite it. Rename ourselves aside first (matching
    // `install_windows_exe` and sweeping stale copies), and restore the parked
    // binary if Cargo exits without writing a replacement.
    #[cfg(target_os = "windows")]
    let _parked_exe = {
        let exe = env::current_exe().map_err(|err| format!("locating current xtask executable: {err}"))?;
        ParkedWindowsExe::park(&exe)?
    };

    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.current_dir(root).args(["run", "--package", "xtask", "--"]).args(install_args(opts));
    run_checked(&mut cmd, "cargo xtask install")
}

fn check_clean_tracked_worktree(root: &Path) -> Result<(), String> {
    // Ignore untracked files (such as `.dove/settings.json` written when opening
    // this repository in Dove); `git pull --ff-only` still refuses to overwrite
    // any untracked file that conflicts with incoming commits.
    let status = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .current_dir(root)
        .output()
        .map_err(|err| format!("running git status: {err}"))?;
    if !status.status.success() {
        return Err("git status failed; are you inside a git checkout?".to_owned());
    }
    let stdout = String::from_utf8_lossy(&status.stdout);
    let dirty: Vec<&str> = stdout.lines().filter(|line| !line.trim().is_empty()).collect();
    if !dirty.is_empty() {
        return Err(format!(
            "working tree has uncommitted changes; commit or stash them before running update:\n{}",
            format_dirty_files(&dirty)
        ));
    }
    Ok(())
}

fn git_pull_ff_only(root: &Path, dry_run: bool) -> Result<(), String> {
    check_clean_tracked_worktree(root)?;
    if dry_run {
        println!("[dry-run] git -C {} pull --ff-only", root.display());
        return Ok(());
    }
    println!("Updating repository with git pull --ff-only...");
    run_checked(Command::new("git").args(["pull", "--ff-only"]).current_dir(root), "git pull --ff-only")
}

#[cfg(unix)]
fn has_live_instance_socket_in(dir: &Path) -> bool {
    use std::os::unix::net::UnixStream;
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with("dove-instance-") && name.ends_with(".sock") && UnixStream::connect(entry.path()).is_ok()
    })
}

#[cfg(unix)]
fn is_dove_running() -> bool {
    let mut dirs = Vec::new();
    if let Some(xdg) = env_path("XDG_RUNTIME_DIR") {
        dirs.push(xdg);
    }
    let tmp = env::temp_dir();
    dirs.push(tmp.clone());
    if let Ok(entries) = fs::read_dir(&tmp) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("dove-") && entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                dirs.push(entry.path());
            }
        }
    }
    dirs.into_iter().any(|dir| has_live_instance_socket_in(&dir))
}

#[cfg(target_os = "windows")]
fn is_dove_running() -> bool {
    let Ok(entries) = fs::read_dir(r"\\.\pipe\") else {
        return false;
    };
    entries.flatten().any(|entry| entry.file_name().to_string_lossy().starts_with("dove-instance-"))
}

fn running_dove_restart_note() -> &'static str {
    if cfg!(target_os = "macos") {
        "Note: Dove is currently running. Fully quit Dove (Cmd+Q or Quit from the menu bar) and relaunch it to use the new build."
    } else {
        "Note: Dove is currently running. Fully quit Dove (or Quit from the system tray) and relaunch it to use the new build."
    }
}

// Release installs need the full, current revision for same-version update notices.
fn set_build_provenance(cmd: &mut Command, root: &Path) {
    let Ok(output) = Command::new("git")
        .args([
            "--no-replace-objects",
            "log",
            "-1",
            "--no-show-signature",
            "--no-notes",
            "--encoding=UTF-8",
            "--format=%H%n%s%n%cs",
            "HEAD",
            "--",
        ])
        .current_dir(root)
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return; // A source archive can still be installed without Git.
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    if let (Some(commit), Some(subject), Some(date)) = (lines.next(), lines.next(), lines.next()) {
        cmd.envs([("DOVE_COMMIT", commit), ("DOVE_COMMIT_SUBJECT", subject), ("DOVE_COMMIT_DATE", date)]);
    }
}

struct BuiltArtifacts {
    dove: PathBuf,
    dove_ctl: Option<PathBuf>,
    flock: Option<PathBuf>,
}

fn build_artifacts(root: &Path, opts: &Options) -> Result<BuiltArtifacts, String> {
    if let Some(binary) = &opts.binary {
        let dove = if binary.is_absolute() { binary.clone() } else { env::current_dir().unwrap_or_default().join(binary) };
        if !dove.is_file() {
            return Err(format!("--binary path does not exist: {}", dove.display()));
        }
        return Ok(BuiltArtifacts { dove, dove_ctl: None, flock: None });
    }

    let profile = if opts.debug { "debug" } else { "release" };
    let target_dir = env_path("CARGO_TARGET_DIR").unwrap_or_else(|| root.join("target"));
    let exe_suffix = env::consts::EXE_SUFFIX;
    let bin_dir = target_dir.join(profile);

    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.current_dir(root).arg("build").arg("--locked");
    if !opts.debug {
        cmd.arg("--release");
        set_build_provenance(&mut cmd, root);
    }
    cmd.args(["-p", "dove"]);
    if opts.with_cli {
        cmd.args(["-p", "dove-ctl", "-p", "dove-agents", "--bin", "dove", "--bin", "dove-ctl", "--bin", "flock"]);
    }
    if opts.native {
        cmd.env("GGML_NATIVE", "ON");
        cmd.env("TRANSCRIBE_CMAKE_ARGS", "-DGGML_NATIVE=ON");
    }
    #[cfg(target_os = "macos")]
    {
        cmd.env("MACOSX_DEPLOYMENT_TARGET", "11.0");
    }

    if opts.dry_run {
        println!("[dry-run] {:?}", cmd);
    } else {
        println!("Building dove ({profile}{})...", if opts.native { ", GGML_NATIVE=ON" } else { "" });
        run_checked(&mut cmd, "cargo build")?;
    }

    Ok(BuiltArtifacts {
        dove: bin_dir.join(format!("dove{exe_suffix}")),
        dove_ctl: opts.with_cli.then(|| bin_dir.join(format!("dove-ctl{exe_suffix}"))),
        flock: opts.with_cli.then(|| bin_dir.join(format!("flock{exe_suffix}"))),
    })
}

fn install(root: &Path, opts: &Options) -> Result<(), String> {
    let version = workspace_version(root)?;
    let artifacts = build_artifacts(root, opts)?;

    #[cfg(target_os = "macos")]
    {
        install_macos(root, &version, &artifacts, opts)
    }
    #[cfg(target_os = "linux")]
    {
        install_linux(root, &version, &artifacts, opts)
    }
    #[cfg(target_os = "windows")]
    {
        install_windows(root, &version, &artifacts, opts)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (root, version, artifacts, opts);
        Err(format!("unsupported operating system: {}", env::consts::OS))
    }
}

fn uninstall(opts: &Options) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        uninstall_macos(opts)
    }
    #[cfg(target_os = "linux")]
    {
        uninstall_linux(opts)
    }
    #[cfg(target_os = "windows")]
    {
        uninstall_windows(opts)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = opts;
        Err(format!("unsupported operating system: {}", env::consts::OS))
    }
}

#[cfg(any(target_os = "macos", test))]
fn render_info_plist(template: &str, version: &str) -> String {
    template.replace("@VERSION@", version)
}

#[cfg(any(target_os = "linux", test))]
fn quote_desktop_exec(path: &str) -> String {
    let needs_quotes = path.chars().any(|c| {
        matches!(
            c,
            ' ' | '\t' | '\n' | '"' | '\'' | '\\' | '>' | '<' | '~' | '|' | '&' | ';' | '$' | '*' | '?' | '#' | '(' | ')' | '`' | '%'
        )
    });
    if !needs_quotes {
        return path.to_owned();
    }
    let mut out = String::with_capacity(path.len() + 4);
    out.push('"');
    for c in path.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[cfg(any(target_os = "linux", test))]
fn render_desktop_entry(template: &str, bin_path: &Path) -> String {
    let bin = bin_path.to_string_lossy();
    let exec_bin = quote_desktop_exec(&bin);
    let mut out = String::with_capacity(template.len() + 64);
    for line in template.lines() {
        if let Some(rest) = line.strip_prefix("Exec=dove ") {
            out.push_str("Exec=");
            out.push_str(&exec_bin);
            out.push(' ');
            out.push_str(rest);
        } else if line == "TryExec=dove" {
            out.push_str("TryExec=");
            out.push_str(&bin);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

fn home_dir() -> Result<PathBuf, String> {
    env_path("HOME")
        .or_else(|| env_path("USERPROFILE"))
        .ok_or_else(|| "cannot determine home directory (HOME / USERPROFILE not set)".to_owned())
}

#[cfg(target_os = "macos")]
fn is_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".dove-xtask-probe-{}", std::process::id()));
    match fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(unix)]
fn dir_on_path(dir: &Path) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|entry| entry == dir)
}

fn run_checked(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd.status().map_err(|err| format!("{label}: {err}"))?;
    if !status.success() {
        return Err(format!("{label} exited with {status}"));
    }
    Ok(())
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut perms = fs::metadata(path).map_err(|err| format!("stat {}: {err}", path.display()))?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).map_err(|err| format!("chmod 755 {}: {err}", path.display()))
}

#[cfg(unix)]
fn atomic_copy_executable(src: &Path, dst: &Path) -> Result<(), String> {
    let parent = dst.parent().ok_or_else(|| format!("no parent for {}", dst.display()))?;
    fs::create_dir_all(parent).map_err(|err| format!("mkdir {}: {err}", parent.display()))?;
    let name = dst.file_name().and_then(|n| n.to_str()).unwrap_or("dove");
    let staged = parent.join(format!(".{name}.new.{}", std::process::id()));
    fs::copy(src, &staged).map_err(|err| format!("copy {} -> {}: {err}", src.display(), staged.display()))?;
    set_executable(&staged)?;
    fs::rename(&staged, dst).map_err(|err| {
        let _ = fs::remove_file(&staged);
        format!("rename {} -> {}: {err}", staged.display(), dst.display())
    })
}

// ---------------------------------------------------------------------------
// macOS
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn macos_app_dir(opts: &Options) -> Result<PathBuf, String> {
    if let Some(dir) = &opts.app_dir {
        return Ok(dir.clone());
    }
    let system_apps = PathBuf::from("/Applications");
    if is_dir_writable(&system_apps) { Ok(system_apps) } else { Ok(home_dir()?.join("Applications")) }
}

#[cfg(target_os = "macos")]
fn macos_bin_dir(opts: &Options) -> Result<PathBuf, String> {
    if let Some(prefix) = &opts.prefix {
        return Ok(prefix.join("bin"));
    }
    let home_local = home_dir()?.join(".local").join("bin");
    if dir_on_path(&home_local) {
        return Ok(home_local);
    }
    let opt_hb = PathBuf::from("/opt/homebrew/bin");
    if dir_on_path(&opt_hb) && is_dir_writable(&opt_hb) {
        return Ok(opt_hb);
    }
    let usr_local = PathBuf::from("/usr/local/bin");
    if dir_on_path(&usr_local) && is_dir_writable(&usr_local) {
        return Ok(usr_local);
    }
    Ok(home_local)
}

#[cfg(target_os = "macos")]
fn install_macos(root: &Path, version: &str, artifacts: &BuiltArtifacts, opts: &Options) -> Result<(), String> {
    install_macos_with_sign(root, version, artifacts, opts, false)
}

#[cfg(target_os = "macos")]
fn install_macos_with_sign(
    root: &Path,
    version: &str,
    artifacts: &BuiltArtifacts,
    opts: &Options,
    force_adhoc: bool,
) -> Result<(), String> {
    use std::os::unix::fs::symlink;

    let app_dir = macos_app_dir(opts)?;
    let bin_dir = macos_bin_dir(opts)?;
    let app_dest = app_dir.join("dove.app");
    let cli_link = bin_dir.join("dove");

    if opts.dry_run {
        println!("[dry-run] assemble and sign {}", app_dest.display());
        println!("[dry-run] symlink {} -> {}", cli_link.display(), app_dest.join("Contents/MacOS/dove").display());
        if artifacts.dove_ctl.is_some() {
            println!("[dry-run] install dove-ctl and flock into {}", bin_dir.display());
        }
        return Ok(());
    }

    fs::create_dir_all(&app_dir).map_err(|err| format!("mkdir {}: {err}", app_dir.display()))?;
    ensure_macos_cli_link_slot(&cli_link)?;
    let staged = app_dir.join(format!(".dove.app.new.{}", std::process::id()));
    let _ = fs::remove_dir_all(&staged);
    let macos_dir = staged.join("Contents").join("MacOS");
    let resources_dir = staged.join("Contents").join("Resources");
    fs::create_dir_all(&macos_dir).map_err(|err| format!("mkdir {}: {err}", macos_dir.display()))?;
    fs::create_dir_all(&resources_dir).map_err(|err| format!("mkdir {}: {err}", resources_dir.display()))?;

    let staged_bin = macos_dir.join("dove");
    fs::copy(&artifacts.dove, &staged_bin)
        .map_err(|err| format!("copy {} -> {}: {err}", artifacts.dove.display(), staged_bin.display()))?;
    set_executable(&staged_bin)?;

    let plist_template =
        fs::read_to_string(root.join("tools/release/macos/Info.plist")).map_err(|err| format!("reading Info.plist: {err}"))?;
    let plist_path = staged.join("Contents").join("Info.plist");
    fs::write(&plist_path, render_info_plist(&plist_template, version))
        .map_err(|err| format!("writing {}: {err}", plist_path.display()))?;

    let icon_src = root.join("assets/brand/dove.icns");
    if icon_src.is_file() {
        fs::copy(&icon_src, resources_dir.join("dove.icns")).map_err(|err| format!("copying icon {}: {err}", icon_src.display()))?;
    }

    let mut installed_cli = Vec::new();
    if artifacts.dove_ctl.is_some() {
        installed_cli.push("dove-ctl");
    }
    if artifacts.flock.is_some() {
        installed_cli.push("flock");
    }
    write_manifest(&resources_dir.join(".xtask-manifest"), &installed_cli)?;

    let entitlements = root.join("tools/release/macos/dove.entitlements");
    if let Err(err) = sign_macos_app(&staged, &entitlements, force_adhoc) {
        let _ = fs::remove_dir_all(&staged);
        return Err(err);
    }

    // Swap staged app into place atomically so a running dove stays intact.
    let backup = app_dir.join(format!(".dove.app.old.{}", std::process::id()));
    let _ = fs::remove_dir_all(&backup);
    let had_existing = app_dest.exists();
    if had_existing {
        fs::rename(&app_dest, &backup).map_err(|err| format!("moving existing {} aside: {err}", app_dest.display()))?;
    }
    if let Err(err) = fs::rename(&staged, &app_dest) {
        if had_existing {
            let _ = fs::rename(&backup, &app_dest);
        }
        let _ = fs::remove_dir_all(&staged);
        return Err(format!("installing {}: {err}", app_dest.display()));
    }
    if had_existing {
        let _ = fs::remove_dir_all(&backup);
    }

    fs::create_dir_all(&bin_dir).map_err(|err| format!("mkdir {}: {err}", bin_dir.display()))?;
    if cli_link.symlink_metadata().is_ok() {
        fs::remove_file(&cli_link).map_err(|err| format!("replacing symlink {}: {err}", cli_link.display()))?;
    }
    symlink(app_dest.join("Contents/MacOS/dove"), &cli_link).map_err(|err| format!("symlink {}: {err}", cli_link.display()))?;

    if let Some(ctl) = &artifacts.dove_ctl {
        atomic_copy_executable(ctl, &bin_dir.join("dove-ctl"))?;
    }
    if let Some(flock) = &artifacts.flock {
        atomic_copy_executable(flock, &bin_dir.join("flock"))?;
    }

    println!("Installed dove {version} -> {}", app_dest.display());
    println!("CLI link: {}", cli_link.display());
    if !dir_on_path(&bin_dir) {
        println!("Note: {} is not on your PATH. Add:\n  export PATH=\"{}:$PATH\"", bin_dir.display(), bin_dir.display());
    }
    if is_dove_running() {
        println!("{}", running_dove_restart_note());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_macos_cli_link_slot(cli_link: &Path) -> Result<(), String> {
    match cli_link.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(format!("{} already exists and is not a symlink; remove it or pass --prefix <dir>", cli_link.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("checking {}: {err}", cli_link.display())),
    }
}

#[cfg(target_os = "macos")]
fn symlink_points_to(link: &Path, expected: &Path) -> bool {
    let Ok(raw_target) = fs::read_link(link) else {
        return false;
    };
    let resolved = if raw_target.is_absolute() {
        normalize_lexical(&raw_target)
    } else if let Some(parent) = link.parent() {
        normalize_lexical(&parent.join(&raw_target))
    } else {
        raw_target
    };
    if resolved == normalize_lexical(expected) {
        return true;
    }
    matches!((fs::canonicalize(&resolved), fs::canonicalize(expected)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(target_os = "macos")]
fn sign_macos_app(app: &Path, entitlements: &Path, force_adhoc: bool) -> Result<(), String> {
    let mut cmd = Command::new("codesign");
    cmd.args(["--force", "--entitlements"]).arg(entitlements);

    if force_adhoc || env::var_os("DOVE_XTASK_ADHOC_SIGN").is_some_and(|v| v == "1") {
        cmd.args(["--sign", "-"]).arg(app);
        return run_checked(&mut cmd, "codesign (ad-hoc)");
    }

    if let Ok(identity) = env::var("MACOS_SIGNING_IDENTITY")
        && !identity.is_empty()
    {
        println!("Signing dove.app with Developer ID identity...");
        cmd.args(["--timestamp", "--options", "runtime", "--sign", &identity]).arg(app);
        return run_checked(&mut cmd, "codesign");
    }

    if let Ok(identity) = env::var("MACOS_SELF_SIGNED_IDENTITY")
        && !identity.is_empty()
    {
        println!("Signing dove.app with self-signed identity...");
        cmd.args(["--sign", &identity]).arg(app);
        return run_checked(&mut cmd, "codesign");
    }

    match ensure_macos_local_identity() {
        Ok((keychain, identity)) => {
            println!("Signing dove.app with local self-signed identity (permissions survive reinstalls)...");
            cmd.arg("--keychain").arg(&keychain).args(["--sign", &identity]).arg(app);
            if run_checked(&mut cmd, "codesign").is_ok() {
                return Ok(());
            }
            eprintln!("xtask: local self-signed codesign failed; falling back to ad-hoc signature");
        }
        Err(err) => {
            eprintln!("xtask: could not create local signing certificate ({err}); falling back to ad-hoc signature");
        }
    }

    let mut adhoc = Command::new("codesign");
    adhoc.args(["--force", "--entitlements"]).arg(entitlements).args(["--sign", "-"]).arg(app);
    run_checked(&mut adhoc, "codesign (ad-hoc)")
}

#[cfg(target_os = "macos")]
fn ensure_macos_local_identity() -> Result<(PathBuf, String), String> {
    use std::process::Stdio;
    let keychain = home_dir()?.join("Library/Keychains/dove-local-signing.keychain-db");
    let password = "dove-local";
    let cn = "dove local self-signed";

    if let Some(hash) = find_codesign_identity(&keychain, cn) {
        let _ = Command::new("security").args(["unlock-keychain", "-p", password]).arg(&keychain).status();
        return Ok((keychain, hash));
    }

    let work = env::temp_dir().join(format!("dove-xtask-cert-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|err| format!("mkdir {}: {err}", work.display()))?;
    let cnf = work.join("cert.cnf");
    let key = work.join("key.pem");
    let cert = work.join("cert.pem");
    let p12 = work.join("id.p12");
    let result = (|| -> Result<(), String> {
        fs::write(
            &cnf,
            format!(
                "[req]\ndistinguished_name = dn\nx509_extensions = ext\nprompt = no\n\
                 [dn]\nCN = {cn}\n\
                 [ext]\nbasicConstraints = critical,CA:false\nkeyUsage = critical,digitalSignature\nextendedKeyUsage = critical,codeSigning\n"
            ),
        )
        .map_err(|err| format!("write cert.cnf: {err}"))?;
        run_checked(
            Command::new("/usr/bin/openssl")
                .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "7300", "-config"])
                .arg(&cnf)
                .arg("-keyout")
                .arg(&key)
                .arg("-out")
                .arg(&cert)
                .stderr(Stdio::null()),
            "openssl req",
        )?;
        run_checked(
            Command::new("/usr/bin/openssl")
                .args(["pkcs12", "-export", "-name", cn, "-inkey"])
                .arg(&key)
                .arg("-in")
                .arg(&cert)
                .args(["-passout", &format!("pass:{password}"), "-out"])
                .arg(&p12)
                .stderr(Stdio::null()),
            "openssl pkcs12",
        )?;
        if !keychain.is_file() {
            if let Some(parent) = keychain.parent() {
                let _ = fs::create_dir_all(parent);
            }
            run_checked(Command::new("security").args(["create-keychain", "-p", password]).arg(&keychain), "security create-keychain")?;
        }
        run_checked(Command::new("security").args(["unlock-keychain", "-p", password]).arg(&keychain), "security unlock-keychain")?;
        run_checked(
            Command::new("security")
                .arg("import")
                .arg(&p12)
                .arg("-k")
                .arg(&keychain)
                .args(["-P", password, "-T", "/usr/bin/codesign"])
                .stdout(Stdio::null()),
            "security import",
        )?;
        run_checked(
            Command::new("security")
                .args(["set-key-partition-list", "-S", "apple-tool:,apple:,codesign:", "-s", "-k", password])
                .arg(&keychain)
                .stdout(Stdio::null()),
            "security set-key-partition-list",
        )?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&work);
    result?;

    let hash = find_codesign_identity(&keychain, cn)
        .ok_or_else(|| "created signing certificate but security find-identity did not list it".to_owned())?;
    Ok((keychain, hash))
}

#[cfg(target_os = "macos")]
fn find_codesign_identity(keychain: &Path, cn: &str) -> Option<String> {
    if !keychain.is_file() {
        return None;
    }
    let output = Command::new("security").args(["find-identity", "-p", "codesigning"]).arg(keychain).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let quoted = format!("\"{cn}\"");
    for line in text.lines() {
        if line.contains(&quoted) {
            let mut parts = line.split_whitespace();
            let _idx = parts.next();
            if let Some(hash) = parts.next() {
                return Some(hash.to_owned());
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn uninstall_macos(opts: &Options) -> Result<(), String> {
    let app_dir = macos_app_dir(opts)?;
    let bin_dir = macos_bin_dir(opts)?;
    let app_dest = app_dir.join("dove.app");
    let cli_link = bin_dir.join("dove");
    let expected_target = app_dest.join("Contents/MacOS/dove");
    let manifest_cli = read_manifest(&app_dest.join("Contents/Resources/.xtask-manifest"));

    if opts.dry_run {
        println!("[dry-run] remove {}", app_dest.display());
        if symlink_points_to(&cli_link, &expected_target) {
            println!("[dry-run] remove {}", cli_link.display());
        }
        for name in ["dove-ctl", "flock"] {
            if opts.with_cli || manifest_cli.iter().any(|entry| entry == name) {
                println!("[dry-run] remove {}", bin_dir.join(name).display());
            }
        }
        return Ok(());
    }

    let remove_cli_link = symlink_points_to(&cli_link, &expected_target);
    if app_dest.exists() {
        fs::remove_dir_all(&app_dest).map_err(|err| format!("removing {}: {err}", app_dest.display()))?;
        println!("Removed {}", app_dest.display());
    }
    if remove_cli_link && remove_file_if_exists(&cli_link)? {
        println!("Removed {}", cli_link.display());
    }
    for name in ["dove-ctl", "flock"] {
        if opts.with_cli || manifest_cli.iter().any(|entry| entry == name) {
            let p = bin_dir.join(name);
            if remove_file_if_exists(&p)? {
                println!("Removed {}", p.display());
            }
        }
    }
    println!("User settings and sessions stay in ~/Library/Application Support/dove.");
    Ok(())
}

// ---------------------------------------------------------------------------
// Linux
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn linux_prefix(opts: &Options) -> Result<PathBuf, String> {
    match &opts.prefix {
        Some(prefix) => Ok(prefix.clone()),
        None => Ok(home_dir()?.join(".local")),
    }
}

#[cfg(target_os = "linux")]
fn install_linux(root: &Path, version: &str, artifacts: &BuiltArtifacts, opts: &Options) -> Result<(), String> {
    let prefix = linux_prefix(opts)?;
    let bin_dir = prefix.join("bin");
    let bin_path = bin_dir.join("dove");
    let share = prefix.join("share");

    if opts.dry_run {
        println!("[dry-run] install {} -> {}", artifacts.dove.display(), bin_path.display());
        println!("[dry-run] install desktop entry, metainfo, and icons under {}", share.display());
        return Ok(());
    }

    atomic_copy_executable(&artifacts.dove, &bin_path)?;
    let mut installed_cli = Vec::new();
    if let Some(ctl) = &artifacts.dove_ctl {
        atomic_copy_executable(ctl, &bin_dir.join("dove-ctl"))?;
        installed_cli.push("dove-ctl");
    }
    if let Some(flock) = &artifacts.flock {
        atomic_copy_executable(flock, &bin_dir.join("flock"))?;
        installed_cli.push("flock");
    }
    write_manifest(&share.join("dove/.xtask-manifest"), &installed_cli)?;

    // Desktop entry, metainfo, license, and icons — matching install.sh layout.
    let apps_dir = share.join("applications");
    fs::create_dir_all(&apps_dir).map_err(|err| format!("mkdir {}: {err}", apps_dir.display()))?;
    let desktop_template =
        fs::read_to_string(root.join("tools/release/linux/dove.desktop")).map_err(|err| format!("reading dove.desktop: {err}"))?;
    fs::write(apps_dir.join("dove.desktop"), render_desktop_entry(&desktop_template, &bin_path))
        .map_err(|err| format!("writing dove.desktop: {err}"))?;

    let metainfo_dir = share.join("metainfo");
    fs::create_dir_all(&metainfo_dir).map_err(|err| format!("mkdir {}: {err}", metainfo_dir.display()))?;
    fs::copy(
        root.join("tools/release/linux/io.github.doveide.dove.metainfo.xml"),
        metainfo_dir.join("io.github.doveide.dove.metainfo.xml"),
    )
    .map_err(|err| format!("copying metainfo: {err}"))?;

    let license_dir = share.join("licenses").join("dove");
    fs::create_dir_all(&license_dir).map_err(|err| format!("mkdir {}: {err}", license_dir.display()))?;
    fs::copy(root.join("LICENSE"), license_dir.join("LICENSE")).map_err(|err| format!("copying LICENSE: {err}"))?;

    for size in ICON_SIZES {
        let src = root.join(format!("assets/brand/app-icon-dark-{size}.png"));
        if src.is_file() {
            let dst_dir = share.join(format!("icons/hicolor/{size}x{size}/apps"));
            fs::create_dir_all(&dst_dir).map_err(|err| format!("mkdir {}: {err}", dst_dir.display()))?;
            fs::copy(&src, dst_dir.join("dove.png")).map_err(|err| format!("copying {}: {err}", src.display()))?;
        }
    }

    let _ = Command::new("update-desktop-database").arg("-q").arg(&apps_dir).status();
    let _ = Command::new("gtk-update-icon-cache").args(["-q", "-t"]).arg(share.join("icons/hicolor")).status();

    println!("Installed dove {version} -> {}", bin_path.display());
    if !dir_on_path(&bin_dir) {
        println!("Note: {} is not on your PATH. Add:\n  export PATH=\"{}:$PATH\"", bin_dir.display(), bin_dir.display());
    }
    if is_dove_running() {
        println!("{}", running_dove_restart_note());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn uninstall_linux(opts: &Options) -> Result<(), String> {
    let prefix = linux_prefix(opts)?;
    let bin_dir = prefix.join("bin");
    let share = prefix.join("share");
    let manifest_path = share.join("dove/.xtask-manifest");
    let manifest_cli = read_manifest(&manifest_path);

    if opts.dry_run {
        println!("[dry-run] remove dove binaries and desktop files from {}", prefix.display());
        return Ok(());
    }

    for name in ["dove", "dove.debug"] {
        remove_file_if_exists(&bin_dir.join(name))?;
    }
    for name in ["dove-ctl", "flock"] {
        if opts.with_cli || manifest_cli.iter().any(|entry| entry == name) {
            remove_file_if_exists(&bin_dir.join(name))?;
        }
    }
    let _ = fs::remove_file(&manifest_path);
    let _ = fs::remove_dir(share.join("dove"));
    let _ = fs::remove_file(share.join("applications/dove.desktop"));
    let _ = fs::remove_file(share.join("metainfo/io.github.doveide.dove.metainfo.xml"));
    for size in ICON_SIZES {
        let _ = fs::remove_file(share.join(format!("icons/hicolor/{size}x{size}/apps/dove.png")));
    }
    let _ = fs::remove_dir_all(share.join("licenses/dove"));
    let _ = Command::new("update-desktop-database").arg("-q").arg(share.join("applications")).status();
    println!("Removed dove from {}. Settings and data stay in ~/.config/dove and ~/.local/share/dove.", prefix.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
fn windows_install_dir(opts: &Options) -> Result<PathBuf, String> {
    if let Some(prefix) = &opts.prefix {
        return Ok(prefix.clone());
    }
    let local = env_path("LOCALAPPDATA")
        .or_else(|| home_dir().ok().map(|h| h.join("AppData").join("Local")))
        .ok_or_else(|| "cannot determine %LOCALAPPDATA%".to_owned())?;
    Ok(local.join("Programs").join("dove"))
}

#[cfg(target_os = "windows")]
fn windows_shortcut_path() -> Option<PathBuf> {
    env_path("APPDATA").map(|dir| dir.join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Dove.lnk"))
}

#[cfg(all(unix, test))]
fn file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(target_os = "windows")]
fn file_identity(path: &Path) -> Option<(u32, u32, u32)> {
    use std::os::windows::io::AsRawHandle as _;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut ByHandleFileInformation) -> i32;
    }

    let file = fs::File::open(path).ok()?;
    let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
    // SAFETY: `file.as_raw_handle()` is a valid open file handle and `info` points to aligned writable memory.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
    if ok == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandle` returned non-zero and initialized `info`.
    let info = unsafe { info.assume_init() };
    Some((info.volume_serial_number, info.file_index_high, info.file_index_low))
}

#[cfg(any(target_os = "windows", test))]
fn same_existing_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(ca), Ok(cb)) if ca == cb) {
        return true;
    }
    matches!((file_identity(a), file_identity(b)), (Some(ia), Some(ib)) if ia == ib)
}

#[cfg(any(target_os = "windows", test))]
fn sweep_old_exes(dir: &Path, file_name: &str) {
    let legacy = format!("{file_name}.old");
    let prefix = format!("{file_name}.old.");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == legacy || name.starts_with(&prefix) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn is_cargo_deps_exe_name(candidate: &str, exe_file_name: &str) -> bool {
    if candidate.eq_ignore_ascii_case(exe_file_name) {
        return true;
    }
    let exe_path = Path::new(exe_file_name);
    let Some(stem) = exe_path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let hashed_prefix = format!("{stem}-");
    let lower_candidate = candidate.to_ascii_lowercase();
    if !lower_candidate.starts_with(&hashed_prefix.to_ascii_lowercase()) {
        return false;
    }
    match exe_path.extension().and_then(|e| e.to_str()) {
        Some(ext) => lower_candidate.ends_with(&format!(".{}", ext.to_ascii_lowercase())),
        None => !lower_candidate.contains('.'),
    }
}

#[cfg(any(target_os = "windows", test))]
fn sweep_deps_old_exes(deps_dir: &Path, exe_file_name: &str) {
    let Ok(entries) = fs::read_dir(deps_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let base = name.strip_suffix(".old").or_else(|| name.split_once(".old.").map(|(base, _)| base));
        if let Some(base) = base
            && is_cargo_deps_exe_name(base, exe_file_name)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(target_os = "windows")]
fn sweep_current_exe_old_copies() {
    if let Ok(exe) = env::current_exe()
        && let Some(parent) = exe.parent()
        && let Some(file_name) = exe.file_name().and_then(|n| n.to_str())
    {
        sweep_old_exes(parent, file_name);
        sweep_deps_old_exes(&parent.join("deps"), file_name);
    }
}

#[cfg(any(target_os = "windows", test))]
fn move_windows_exe_aside(exe: &Path) -> Result<Option<PathBuf>, String> {
    let parent = exe.parent().ok_or_else(|| format!("no parent for {}", exe.display()))?;
    let file_name = exe.file_name().and_then(|n| n.to_str()).ok_or_else(|| format!("invalid file name {}", exe.display()))?;
    sweep_old_exes(parent, file_name);

    if !exe.exists() {
        return Ok(None);
    }

    let pid = std::process::id();
    let mut backup = parent.join(format!("{file_name}.old.{pid}"));
    let mut attempt = 0u32;
    while backup.exists() {
        attempt += 1;
        backup = parent.join(format!("{file_name}.old.{pid}.{attempt}"));
    }

    fs::rename(exe, &backup).map_err(|err| format!("moving running {} aside: {err}", exe.display()))?;
    Ok(Some(backup))
}

#[cfg(any(target_os = "windows", test))]
struct ParkedWindowsExe {
    entries: Vec<(PathBuf, PathBuf)>,
}

#[cfg(any(target_os = "windows", test))]
impl ParkedWindowsExe {
    fn park(exe: &Path) -> Result<Option<Self>, String> {
        let parent = exe.parent().ok_or_else(|| format!("no parent for {}", exe.display()))?;
        let file_name = exe.file_name().and_then(|n| n.to_str()).ok_or_else(|| format!("invalid file name {}", exe.display()))?;
        let deps_dir = parent.join("deps");
        sweep_deps_old_exes(&deps_dir, file_name);

        // Locate any Cargo `deps/` hardlinks sharing `exe`'s file identity
        // BEFORE moving `exe` aside so `same_existing_file` can compare them.
        let mut deps_hardlinks = Vec::new();
        if exe.exists()
            && let Ok(entries) = fs::read_dir(&deps_dir)
        {
            for entry in entries.flatten() {
                let candidate = entry.path();
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if is_cargo_deps_exe_name(&name, file_name) && same_existing_file(exe, &candidate) {
                    deps_hardlinks.push(candidate);
                }
            }
        }

        let mut parked = Self { entries: Vec::new() };
        if let Some(backup) = move_windows_exe_aside(exe)? {
            parked.entries.push((exe.to_path_buf(), backup));
        }
        for dep in deps_hardlinks {
            if let Some(backup) = move_windows_exe_aside(&dep)? {
                parked.entries.push((dep, backup));
            }
        }
        Ok((!parked.entries.is_empty()).then_some(parked))
    }
}

#[cfg(any(target_os = "windows", test))]
impl Drop for ParkedWindowsExe {
    fn drop(&mut self) {
        for (original, backup) in self.entries.iter().rev() {
            if !original.exists() {
                let _ = fs::rename(backup, original);
            }
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn install_windows_exe(src: &Path, dst: &Path) -> Result<bool, String> {
    if same_existing_file(src, dst) {
        return Ok(false);
    }
    let parent = dst.parent().ok_or_else(|| format!("no parent for {}", dst.display()))?;
    fs::create_dir_all(parent).map_err(|err| format!("mkdir {}: {err}", parent.display()))?;
    let backup = move_windows_exe_aside(dst)?;
    if let Err(err) = fs::copy(src, dst) {
        if let Some(backup) = &backup {
            let _ = fs::rename(backup, dst);
        }
        return Err(format!("copy {} -> {}: {err}", src.display(), dst.display()));
    }
    let previous_still_running = backup.is_some_and(|backup| fs::remove_file(&backup).is_err());
    Ok(previous_still_running)
}

#[cfg(any(target_os = "windows", test))]
fn ps_quote(value: &str) -> String {
    value.replace('\'', "''")
}

#[cfg(any(target_os = "windows", test))]
const PS_BROADCAST_ENV: &str = r#"Add-Type -Namespace DoveXtask -Name Native -MemberDefinition '[DllImport("user32.dll", SetLastError=true, CharSet=CharSet.Unicode)] public static extern IntPtr SendMessageTimeoutW(IntPtr hWnd, uint Msg, UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);' -ErrorAction SilentlyContinue; $res = [UIntPtr]::Zero; [void][DoveXtask.Native]::SendMessageTimeoutW([IntPtr]0xffff, 0x001A, [UIntPtr]::Zero, 'Environment', 2, 5000, [ref]$res)"#;

#[cfg(any(target_os = "windows", test))]
fn windows_add_path_script(dir: &Path) -> String {
    let dir_str = ps_quote(&dir.to_string_lossy());
    format!(
        "$ErrorActionPreference = 'Stop'; \
         $dir = '{dir_str}'; \
         $norm = $dir.Trim().TrimEnd('\\', '/'); \
         $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment'); \
         $changed = $false; \
         try {{ \
           $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames); \
           $kind = try {{ $key.GetValueKind('Path') }} catch {{ [Microsoft.Win32.RegistryValueKind]::ExpandString }}; \
           if ($kind -ne [Microsoft.Win32.RegistryValueKind]::String) {{ $kind = [Microsoft.Win32.RegistryValueKind]::ExpandString }}; \
           $parts = if ($raw) {{ $raw -split ';' }} else {{ @() }}; \
           $exists = $false; \
           foreach ($p in $parts) {{ if ($p.Trim().TrimEnd('\\', '/') -ieq $norm) {{ $exists = $true; break }} }}; \
           if (-not $exists) {{ \
             if ([string]::IsNullOrEmpty($raw)) {{ $next = $dir }} \
             elseif ($raw.EndsWith(';')) {{ $next = $raw + $dir }} \
             else {{ $next = $raw + ';' + $dir }}; \
             $key.SetValue('Path', $next, $kind); \
             $changed = $true \
           }} \
         }} finally {{ $key.Close() }}; \
         if ($changed) {{ {PS_BROADCAST_ENV} }}"
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_remove_path_script(dir: &Path) -> String {
    let dir_str = ps_quote(&dir.to_string_lossy());
    format!(
        "$ErrorActionPreference = 'Stop'; \
         $dir = '{dir_str}'; \
         $norm = $dir.Trim().TrimEnd('\\', '/'); \
         $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true); \
         $changed = $false; \
         if ($null -ne $key) {{ \
           try {{ \
             $raw = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames); \
             if ($null -ne $raw) {{ \
               $kind = try {{ $key.GetValueKind('Path') }} catch {{ [Microsoft.Win32.RegistryValueKind]::ExpandString }}; \
               if ($kind -ne [Microsoft.Win32.RegistryValueKind]::String) {{ $kind = [Microsoft.Win32.RegistryValueKind]::ExpandString }}; \
               $kept = @(); \
               foreach ($p in ([string]$raw -split ';')) {{ \
                 if ($p.Trim().TrimEnd('\\', '/') -ieq $norm) {{ $changed = $true }} \
                 else {{ $kept += $p }} \
               }}; \
               if ($changed) {{ \
                 $next = ($kept -join ';').Trim(';'); \
                 if ([string]::IsNullOrEmpty($next)) {{ $key.DeleteValue('Path', $false) }} \
                 else {{ $key.SetValue('Path', $next, $kind) }} \
               }} \
             }} \
           }} finally {{ $key.Close() }} \
         }}; \
         if ($changed) {{ {PS_BROADCAST_ENV} }}"
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_shortcut_script(shortcut: &Path, target: &Path, working_dir: &Path) -> String {
    let lnk_str = ps_quote(&shortcut.to_string_lossy());
    let dest_str = ps_quote(&target.to_string_lossy());
    let work_str = ps_quote(&working_dir.to_string_lossy());
    format!(
        "$ErrorActionPreference = 'Stop'; \
         $ws = New-Object -ComObject WScript.Shell; \
         $s = $ws.CreateShortcut('{lnk_str}'); \
         $s.TargetPath = '{dest_str}'; \
         $s.WorkingDirectory = '{work_str}'; \
         $s.IconLocation = '{dest_str},0'; \
         $s.Save()"
    )
}

#[cfg(target_os = "windows")]
fn run_powershell(script: &str, label: &str) -> Result<(), String> {
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|err| format!("{label}: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() { format!("{label} exited with {}", output.status) } else { format!("{label}: {stderr}") });
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn install_windows(_root: &Path, version: &str, artifacts: &BuiltArtifacts, opts: &Options) -> Result<(), String> {
    let dir = windows_install_dir(opts)?;
    let dest = dir.join("dove.exe");

    if opts.dry_run {
        println!("[dry-run] install {} -> {}", artifacts.dove.display(), dest.display());
        println!("[dry-run] ensure {} is on user PATH and create Start Menu shortcut", dir.display());
        return Ok(());
    }

    fs::create_dir_all(&dir).map_err(|err| format!("mkdir {}: {err}", dir.display()))?;
    let replaced_running_exe = install_windows_exe(&artifacts.dove, &dest)?;
    let pdb = artifacts.dove.with_extension("pdb");
    if pdb.is_file() && !same_existing_file(&pdb, &dir.join("dove.pdb")) {
        let _ = fs::copy(&pdb, dir.join("dove.pdb"));
    }
    let mut installed_cli = Vec::new();
    if let Some(ctl) = &artifacts.dove_ctl {
        install_windows_exe(ctl, &dir.join("dove-ctl.exe"))?;
        installed_cli.push("dove-ctl.exe");
    }
    if let Some(flock) = &artifacts.flock {
        install_windows_exe(flock, &dir.join("flock.exe"))?;
        installed_cli.push("flock.exe");
    }
    write_manifest(&dir.join(".xtask-manifest"), &installed_cli)?;

    run_powershell(&windows_add_path_script(&dir), "updating user PATH")?;

    if let Some(shortcut) = windows_shortcut_path() {
        if let Some(parent) = shortcut.parent() {
            fs::create_dir_all(parent).map_err(|err| format!("mkdir {}: {err}", parent.display()))?;
        }
        let work_dir = home_dir()?;
        run_powershell(&windows_shortcut_script(&shortcut, &dest, &work_dir), "creating Start Menu shortcut")?;
    }

    println!("Installed dove {version} -> {}", dest.display());
    println!("Open a new terminal to run: dove .");
    if replaced_running_exe || is_dove_running() {
        println!("{}", running_dove_restart_note());
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn uninstall_windows(opts: &Options) -> Result<(), String> {
    let dir = windows_install_dir(opts)?;
    let manifest_path = dir.join(".xtask-manifest");
    let manifest_cli = read_manifest(&manifest_path);

    if opts.dry_run {
        println!("[dry-run] remove {}", dir.display());
        println!("[dry-run] remove {} from user PATH", dir.display());
        return Ok(());
    }

    sweep_old_exes(&dir, "dove.exe");
    for name in ["dove.exe", "dove.pdb"] {
        remove_file_if_exists(&dir.join(name)).map_err(|err| format!("{err} (close any running dove instance and try again)"))?;
    }
    for name in ["dove-ctl.exe", "flock.exe"] {
        if opts.with_cli || manifest_cli.iter().any(|entry| entry == name) {
            sweep_old_exes(&dir, name);
            remove_file_if_exists(&dir.join(name))?;
        }
    }
    let _ = fs::remove_file(&manifest_path);
    let _ = fs::remove_dir(&dir);

    run_powershell(&windows_remove_path_script(&dir), "removing install dir from user PATH")?;

    if let Some(shortcut) = windows_shortcut_path() {
        remove_file_if_exists(&shortcut)?;
    }
    println!("Removed dove from {}. Settings and data stay in %APPDATA%\\dove.", dir.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_install_update_uninstall_and_flags() {
        let (action, opts) = parse_args(&vec_s(&["install", "--native", "--with-cli", "--prefix", "./local", "--dry-run"])).unwrap();
        assert_eq!(action, Action::Install);
        assert!(opts.native && opts.with_cli && opts.dry_run && !opts.debug);
        let prefix = opts.prefix.unwrap();
        assert!(prefix.is_absolute(), "relative --prefix must be absolutized: {}", prefix.display());
        assert!(prefix.ends_with("local"), "unexpected prefix: {}", prefix.display());

        let (action, opts) = parse_args(&vec_s(&["update", "--debug", "--app-dir=./apps"])).unwrap();
        assert_eq!(action, Action::Update);
        assert!(opts.debug);
        let app_dir = opts.app_dir.unwrap();
        assert!(app_dir.is_absolute(), "relative --app-dir must be absolutized: {}", app_dir.display());
        assert!(app_dir.ends_with("apps"), "unexpected app_dir: {}", app_dir.display());

        let (action, _) = parse_args(&vec_s(&["uninstall"])).unwrap();
        assert_eq!(action, Action::Uninstall);

        assert!(parse_args(&vec_s(&["unknown"])).is_err());
        assert!(parse_args(&vec_s(&["install", "--bogus"])).is_err());
        assert!(parse_args(&vec_s(&["install", "--prefix", ""])).is_err());
        assert!(parse_args(&vec_s(&["install", "--prefix="])).is_err());
        assert!(parse_args(&vec_s(&["install", "--app-dir", "   "])).is_err());
        assert!(parse_args(&vec_s(&["install", "--app-dir="])).is_err());
        assert!(parse_args(&vec_s(&["install", "--binary="])).is_err());
    }

    #[test]
    fn renders_plist_and_desktop_entry_paths() {
        let plist = "<string>@VERSION@</string><string>@VERSION@</string>";
        assert_eq!(render_info_plist(plist, "0.2.0"), "<string>0.2.0</string><string>0.2.0</string>");

        let desktop = "[Desktop Entry]\nName=dove\nExec=dove %F\nTryExec=dove\nIcon=dove\n";
        let rendered = render_desktop_entry(desktop, Path::new("/home/me/.local/bin/dove"));
        assert!(rendered.contains("Exec=/home/me/.local/bin/dove %F\n"), "{rendered}");
        assert!(rendered.contains("TryExec=/home/me/.local/bin/dove\n"), "{rendered}");
        assert!(rendered.contains("Icon=dove\n"), "{rendered}");

        let spaced = render_desktop_entry(desktop, Path::new("/home/my user/bin/$dove"));
        assert!(spaced.contains("Exec=\"/home/my user/bin/\\$dove\" %F\n"), "{spaced}");
        assert!(spaced.contains("TryExec=/home/my user/bin/$dove\n"), "{spaced}");
    }

    #[test]
    fn windows_scripts_preserve_expand_sz_and_set_working_dir() {
        let add = windows_add_path_script(Path::new(r"C:\Users\me\AppData\Local\Programs\dove"));
        assert!(add.contains("DoNotExpandEnvironmentNames"), "{add}");
        assert!(add.contains("GetValueKind('Path')"), "{add}");
        assert!(add.contains("SendMessageTimeoutW"), "{add}");
        assert!(!add.contains("GetEnvironmentVariable"), "{add}");

        let remove = windows_remove_path_script(Path::new(r"C:\Users\me\AppData\Local\Programs\dove"));
        assert!(remove.contains("DoNotExpandEnvironmentNames"), "{remove}");
        assert!(remove.contains("GetValueKind('Path')"), "{remove}");
        assert!(remove.contains("DeleteValue('Path'"), "{remove}");

        let shortcut = windows_shortcut_script(
            Path::new(r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Dove.lnk"),
            Path::new(r"C:\Users\me\AppData\Local\Programs\dove\dove.exe"),
            Path::new(r"C:\Users\me"),
        );
        assert!(shortcut.contains("$s.WorkingDirectory = 'C:\\Users\\me'"), "{shortcut}");
    }

    #[test]
    fn windows_exe_replace_handles_same_path_and_multiple_old_files() {
        let tmp = env::temp_dir().join(format!("dove-xtask-winexe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("src.exe");
        let dst = tmp.join("dove.exe");
        fs::write(&src, b"v2").unwrap();
        fs::write(&dst, b"v1").unwrap();
        // Simulate a stale leftover .old file from an earlier run.
        fs::write(tmp.join("dove.exe.old"), b"v0").unwrap();
        fs::write(tmp.join("dove.exe.old.999999"), b"v0").unwrap();

        assert!(!install_windows_exe(&src, &dst).unwrap());
        assert_eq!(fs::read(&dst).unwrap(), b"v2");
        assert!(!tmp.join("dove.exe.old").exists());
        assert!(!tmp.join("dove.exe.old.999999").exists());

        // Replacing a file with itself is a safe no-op.
        assert!(!install_windows_exe(&dst, &dst).unwrap());
        assert_eq!(fs::read(&dst).unwrap(), b"v2");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parked_windows_exe_sweeps_stale_copies_preserves_replacement_and_restores_on_failure() {
        let tmp = env::temp_dir().join(format!("dove-xtask-park-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let exe = tmp.join("xtask.exe");
        let stale_legacy = tmp.join("xtask.exe.old");
        let stale_pid = tmp.join("xtask.exe.old.999999");
        let unrelated = tmp.join("xtask.d");
        fs::write(&exe, b"v1").unwrap();
        fs::write(&stale_legacy, b"v0").unwrap();
        fs::write(&stale_pid, b"v0").unwrap();
        fs::write(&unrelated, b"deps").unwrap();

        // Parking sweeps stale copies and moves the executable out of the way so Cargo can rebuild it.
        let parked = ParkedWindowsExe::park(&exe).unwrap().expect("existing exe must be parked");
        assert!(!exe.exists());
        assert!(!stale_legacy.exists());
        assert!(!stale_pid.exists());
        assert!(unrelated.is_file());
        let first_backup = parked.entries[0].1.clone();
        assert_eq!(fs::read(&first_backup).unwrap(), b"v1");

        // When Cargo writes a rebuilt binary, dropping the guard keeps the replacement intact.
        fs::write(&exe, b"v2").unwrap();
        drop(parked);
        assert_eq!(fs::read(&exe).unwrap(), b"v2");
        assert_eq!(fs::read(&first_backup).unwrap(), b"v1");

        // A later run sweeps the earlier parked copy, and restores `exe` if Cargo fails before writing one.
        let parked = ParkedWindowsExe::park(&exe).unwrap().expect("rebuilt exe must be parked");
        assert!(!exe.exists());
        drop(parked);
        assert_eq!(fs::read(&exe).unwrap(), b"v2");
        assert!(!first_backup.exists());

        // Parking a missing binary still sweeps stale copies and returns None.
        fs::remove_file(&exe).unwrap();
        fs::write(&stale_pid, b"v0").unwrap();
        assert!(ParkedWindowsExe::park(&exe).unwrap().is_none());
        assert!(!stale_pid.exists());
        assert!(unrelated.is_file());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parked_windows_exe_also_parks_and_restores_cargo_deps_hardlinks() {
        let tmp = env::temp_dir().join(format!("dove-xtask-park-deps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let deps = tmp.join("deps");
        fs::create_dir_all(&deps).unwrap();

        let exe = tmp.join("xtask.exe");
        let deps_exe = deps.join("xtask.exe");
        let deps_hashed = deps.join("xtask-deadbeef.exe");
        let deps_unrelated = deps.join("xtask-other.exe");
        let deps_stale = deps.join("xtask-1234abcd.exe.old.99999");

        fs::write(&exe, b"v1").unwrap();
        fs::hard_link(&exe, &deps_exe).unwrap();
        fs::hard_link(&exe, &deps_hashed).unwrap();
        fs::write(&deps_unrelated, b"unrelated").unwrap();
        fs::write(&deps_stale, b"stale").unwrap();

        let parked = ParkedWindowsExe::park(&exe).unwrap().expect("exe and deps hardlinks must be parked");
        assert!(!exe.exists());
        assert!(!deps_exe.exists(), "hardlinked deps/xtask.exe must be parked");
        assert!(!deps_hashed.exists(), "hardlinked deps/xtask-<hash>.exe must be parked");
        assert!(deps_unrelated.is_file(), "non-hardlinked deps binary must be untouched");
        assert!(!deps_stale.exists(), "stale deps .old.* copy must be swept");
        assert_eq!(parked.entries.len(), 3);

        // If Cargo fails before rebuilding, dropping restores both `exe` and its `deps/` hardlinks.
        drop(parked);
        assert_eq!(fs::read(&exe).unwrap(), b"v1");
        assert_eq!(fs::read(&deps_exe).unwrap(), b"v1");
        assert_eq!(fs::read(&deps_hashed).unwrap(), b"v1");

        // When Cargo replaces them, dropping keeps the replacements intact.
        let parked = ParkedWindowsExe::park(&exe).unwrap().expect("re-parked");
        fs::write(&exe, b"v2").unwrap();
        fs::write(&deps_exe, b"v2").unwrap();
        fs::write(&deps_hashed, b"v2").unwrap();
        drop(parked);
        assert_eq!(fs::read(&exe).unwrap(), b"v2");
        assert_eq!(fs::read(&deps_exe).unwrap(), b"v2");
        assert_eq!(fs::read(&deps_hashed).unwrap(), b"v2");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn install_args_round_trip_every_option() {
        let tmp = env::temp_dir().join("dove-xtask-args");
        let opts = Options {
            prefix: Some(normalize_lexical(&tmp.join("prefix"))),
            app_dir: Some(normalize_lexical(&tmp.join("apps"))),
            binary: Some(normalize_lexical(&tmp.join("dove-bin"))),
            debug: true,
            native: true,
            with_cli: true,
            dry_run: true,
        };
        let forwarded: Vec<String> = install_args(&opts).into_iter().map(|s| s.to_string_lossy().into_owned()).collect();
        let (action, parsed) = parse_args(&forwarded).unwrap();
        assert_eq!(action, Action::Install);
        assert_eq!(parsed, opts);
    }

    #[test]
    fn clean_worktree_check_ignores_untracked_files_and_lists_dirty_tracked_files() {
        let tmp = env::temp_dir().join(format!("dove-xtask-git-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let git = |args: &[&str]| {
            let status = Command::new("git").args(args).current_dir(&tmp).status().unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        fs::write(tmp.join("tracked.txt"), "v1\n").unwrap();
        git(&["add", "tracked.txt"]);
        git(&["commit", "-q", "--no-gpg-sign", "-m", "initial"]);

        // Untracked files such as `.dove/settings.json` must not block update.
        fs::create_dir_all(tmp.join(".dove")).unwrap();
        fs::write(tmp.join(".dove/settings.json"), "{}\n").unwrap();
        check_clean_tracked_worktree(&tmp).unwrap();

        // Modified tracked files must still block update and appear in the error.
        fs::write(tmp.join("tracked.txt"), "v2\n").unwrap();
        let err = check_clean_tracked_worktree(&tmp).unwrap_err();
        assert!(err.contains("tracked.txt"), "expected dirty file in error: {err}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn format_dirty_files_caps_long_lists() {
        let lines: Vec<String> = (1..=13).map(|i| format!(" M file-{i}.rs")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let formatted = format_dirty_files(&refs);
        assert!(formatted.contains("file-1.rs"));
        assert!(formatted.contains("file-10.rs"));
        assert!(!formatted.contains("file-11.rs"));
        assert!(formatted.contains("... (+3 more)"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_instance_socket_detection_checks_liveness() {
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::time::{Duration, Instant};

        let tmp = env::temp_dir().join(format!("dove-xtask-sock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        assert!(!has_live_instance_socket_in(&tmp));

        let sock = tmp.join("dove-instance-test.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        assert!(has_live_instance_socket_in(&tmp));

        drop(listener);
        // Parallel tests spawn subprocesses (`git`, etc.): a child between `fork()` and
        // `execve()` briefly holds a duplicate of the listener fd, keeping the socket live
        // until it execs. Wait for the OS to finish tearing down the listener before testing
        // that the leftover stale socket file does not count as a running instance (#642).
        let deadline = Instant::now() + Duration::from_secs(5);
        while UnixStream::connect(&sock).is_ok() {
            assert!(Instant::now() < deadline, "dropped listener socket stayed connectable");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(sock.exists(), "stale socket file should still exist on disk");
        assert!(!has_live_instance_socket_in(&tmp), "stale socket must not count as running");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reads_workspace_version_from_repo_cargo_toml() {
        let root = repo_root().unwrap();
        let version = workspace_version(&root).unwrap();
        assert!(!version.is_empty());
        assert!(version.split('.').count() >= 3, "unexpected version {version:?}");
    }

    #[test]
    fn dry_run_install_and_uninstall_succeed_without_touching_disk() {
        let root = repo_root().unwrap();
        let tmp = env::temp_dir().join(format!("dove-xtask-dry-{}", std::process::id()));
        let opts =
            Options { prefix: Some(tmp.join("prefix")), app_dir: Some(tmp.join("apps")), debug: true, dry_run: true, ..Options::default() };
        install(&root, &opts).unwrap();
        uninstall(&opts).unwrap();
        assert!(!tmp.exists(), "dry-run must not create directories");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_install_and_uninstall_preserve_unrelated_binaries_and_links() {
        use std::os::unix::fs::symlink;

        let root = repo_root().unwrap();
        let tmp = env::temp_dir().join(format!("dove-xtask-mac-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("prefix/bin")).unwrap();
        let stub = tmp.join("dove-stub");
        fs::write(&stub, "#!/bin/sh\necho dove-stub\n").unwrap();
        set_executable(&stub).unwrap();

        // Pre-existing unrelated Homebrew-style `flock` binary in the same bin_dir.
        let homebrew_flock = tmp.join("prefix/bin/flock");
        fs::write(&homebrew_flock, "#!/bin/sh\necho homebrew-flock\n").unwrap();

        // Pre-existing regular file at `prefix/bin/dove` must not be clobbered.
        let existing_dove = tmp.join("prefix/bin/dove");
        fs::write(&existing_dove, "not-a-symlink").unwrap();
        let opts = Options {
            prefix: Some(tmp.join("prefix")),
            app_dir: Some(tmp.join("Applications")),
            binary: Some(stub.clone()),
            ..Options::default()
        };
        assert!(
            install_macos_with_sign(&root, "0.0.0-test", &BuiltArtifacts { dove: stub.clone(), dove_ctl: None, flock: None }, &opts, true,)
                .is_err()
        );
        assert_eq!(fs::read_to_string(&existing_dove).unwrap(), "not-a-symlink");
        fs::remove_file(&existing_dove).unwrap();

        // Normal install without --with-cli.
        install_macos_with_sign(&root, "0.0.0-test", &BuiltArtifacts { dove: stub.clone(), dove_ctl: None, flock: None }, &opts, true)
            .unwrap();
        assert!(tmp.join("Applications/dove.app/Contents/MacOS/dove").is_file());
        assert!(tmp.join("Applications/dove.app/Contents/Info.plist").is_file());
        assert!(tmp.join("Applications/dove.app/Contents/Resources/dove.icns").is_file());
        assert!(tmp.join("prefix/bin/dove").symlink_metadata().is_ok());

        // Uninstall removes dove.app and dove symlink, but leaves unrelated flock intact.
        uninstall(&opts).unwrap();
        assert!(!tmp.join("Applications/dove.app").exists());
        assert!(tmp.join("prefix/bin/dove").symlink_metadata().is_err());
        assert!(homebrew_flock.is_file(), "unrelated flock binary must not be deleted");

        // An unrelated symlink at prefix/bin/dove pointing elsewhere must also survive uninstall.
        symlink(tmp.join("other-dove"), &existing_dove).unwrap();
        uninstall(&opts).unwrap();
        assert!(existing_dove.symlink_metadata().is_ok(), "unrelated dove symlink must not be deleted");
        fs::remove_file(&existing_dove).unwrap();

        // Install with --with-cli records manifest so uninstall cleans up dove-ctl and flock.
        let ctl_stub = tmp.join("dove-ctl-stub");
        let flock_stub = tmp.join("flock-stub");
        fs::write(&ctl_stub, "#!/bin/sh\necho ctl\n").unwrap();
        fs::write(&flock_stub, "#!/bin/sh\necho flock\n").unwrap();
        install_macos_with_sign(
            &root,
            "0.0.0-test",
            &BuiltArtifacts { dove: stub, dove_ctl: Some(ctl_stub), flock: Some(flock_stub) },
            &opts,
            true,
        )
        .unwrap();
        assert!(tmp.join("prefix/bin/dove-ctl").is_file());
        assert!(tmp.join("prefix/bin/flock").is_file());
        uninstall(&opts).unwrap();
        assert!(!tmp.join("prefix/bin/dove-ctl").exists());
        assert!(!tmp.join("prefix/bin/flock").exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_install_and_uninstall_round_trip_with_stub_binary() {
        let root = repo_root().unwrap();
        let tmp = env::temp_dir().join(format!("dove-xtask-linux-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("prefix/bin")).unwrap();
        let stub = tmp.join("dove-stub");
        fs::write(&stub, "#!/bin/sh\necho dove-stub\n").unwrap();
        set_executable(&stub).unwrap();

        // Pre-existing unrelated `flock` binary must survive uninstall when --with-cli wasn't used.
        let unrelated_flock = tmp.join("prefix/bin/flock");
        fs::write(&unrelated_flock, "#!/bin/sh\necho util-linux-flock\n").unwrap();

        let opts = Options { prefix: Some(tmp.join("prefix")), binary: Some(stub), ..Options::default() };
        install(&root, &opts).unwrap();
        assert!(tmp.join("prefix/bin/dove").is_file());
        let desktop = fs::read_to_string(tmp.join("prefix/share/applications/dove.desktop")).unwrap();
        assert!(desktop.contains(&format!("Exec={}/prefix/bin/dove", tmp.display())));

        uninstall(&opts).unwrap();
        assert!(!tmp.join("prefix/bin/dove").exists());
        assert!(!tmp.join("prefix/share/applications/dove.desktop").exists());
        assert!(unrelated_flock.is_file(), "unrelated flock binary must not be deleted");
        let _ = fs::remove_dir_all(&tmp);
    }
}
