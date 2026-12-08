//! Finding the LLVM tools the disassembly needs, and installing them when
//! they are missing.
//!
//! LLVM ships with many toolchains, so the tools are looked for on `PATH`
//! (also as `llvm-objdump-19` and the like), in rustup's `llvm-tools`
//! component, in Visual Studio's bundled LLVM, in `Program Files\LLVM`,
//! Homebrew's keg and Xcode on macOS, and `/usr/lib/llvm-*` on Linux. The
//! newest of several copies is not preferred over the first found: the
//! order above goes from the user's own choice to bundled copies.

use std::{
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, OnceLock},
};

use crate::process::{self, Cancel};

/// An LLVM tool the disassembly uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    /// Disassembles (every architecture LLVM knows).
    Objdump,
    /// Simulates a loop's throughput on a CPU's scheduling model.
    Mca,
    /// Demangles C++, Rust, Swift and MSVC symbol names.
    Cxxfilt,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Objdump, Tool::Mca, Tool::Cxxfilt];

    pub fn program(self) -> &'static str {
        match self {
            Tool::Objdump => "llvm-objdump",
            Tool::Mca => "llvm-mca",
            Tool::Cxxfilt => "llvm-cxxfilt",
        }
    }
}

/// Where each tool was found (`None`: looked for, not found).
static CACHE: LazyLock<Mutex<Vec<(Tool, Option<PathBuf>)>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn cache() -> &'static Mutex<Vec<(Tool, Option<PathBuf>)>> {
    &CACHE
}

/// Where `tool` is, looked up once (until [`rescan`]).
pub fn find(tool: Tool) -> Option<PathBuf> {
    if let Some((_, path)) = cache().lock().unwrap().iter().find(|(cached, _)| *cached == tool) {
        return path.clone();
    }
    let path = search(tool.program());
    cache().lock().unwrap().push((tool, path.clone()));
    path
}

/// Forget where the tools were (after installing them).
pub fn rescan() {
    cache().lock().unwrap().clear();
}

fn search(name: &str) -> Option<PathBuf> {
    if let Some(path) = dove_os::paths::find_program(name) {
        return Some(path);
    }
    // Distributions install versioned names (llvm-objdump-19).
    for version in (10..=30).rev() {
        if let Some(path) = dove_os::paths::find_program(&format!("{name}-{version}")) {
            return Some(path);
        }
    }
    install_dirs()
        .into_iter()
        .map(|dir| dir.join(dove_os::paths::exe(name)))
        .find(|path| path.is_file())
}

/// Folders that hold LLVM tools outside `PATH`, in the order to try them:
/// rustup's `llvm-tools`, then wherever each system puts LLVM (Program
/// Files and Visual Studio's component, Homebrew's and Xcode's,
/// `/usr/lib/llvm-*`).
fn install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    // rustup's `llvm-tools` component.
    if let Some(sysroot) = rust_sysroot()
        && let Ok(entries) = std::fs::read_dir(sysroot.join("lib").join("rustlib")) {
            for entry in entries.flatten() {
                let bin = entry.path().join("bin");
                if bin.join(dove_os::paths::exe("llvm-objdump")).is_file() {
                    dirs.push(bin);
                }
            }
        }
    let arch = if cfg!(target_arch = "aarch64") { "ARM64" } else { "x64" };
    for root in dove_os::paths::app_roots() {
        dirs.push(root.join("LLVM").join("bin"));
        // Visual Studio's clang/LLVM component, newest version first.
        let studio = root.join("Microsoft Visual Studio");
        let mut found = Vec::new();
        for version in read_dirs(&studio) {
            for edition in read_dirs(&version) {
                let bin = edition.join("VC").join("Tools").join("Llvm").join(arch).join("bin");
                if bin.is_dir() {
                    found.push(bin);
                }
            }
        }
        found.sort();
        found.reverse();
        dirs.extend(found);
    }
    dirs.push(PathBuf::from("/opt/homebrew/opt/llvm/bin"));
    dirs.push(PathBuf::from("/usr/local/opt/llvm/bin"));
    if let Some(xcrun) = dove_os::paths::which("xcrun")
        && let Ok(output) = process::run(process::hidden(&xcrun).args(["--find", "llvm-objdump"]), None, &Cancel::new())
        && output.success
        && let Some(dir) = Path::new(output.stdout.trim()).parent()
    {
        dirs.push(dir.to_path_buf());
    }
    let mut found: Vec<PathBuf> = read_dirs(Path::new("/usr/lib"))
        .into_iter()
        .filter(|dir| dir.file_name().is_some_and(|name| name.to_string_lossy().starts_with("llvm-")))
        .map(|dir| dir.join("bin"))
        .collect();
    found.sort_by_key(|dir| std::cmp::Reverse(llvm_version(dir)));
    dirs.extend(found);
    dirs
}

/// The version in `/usr/lib/llvm-18/bin`.
fn llvm_version(bin: &Path) -> u32 {
    bin.parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_string_lossy().strip_prefix("llvm-").and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

fn read_dirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// rustc's sysroot, where rustup's `llvm-tools` component installs.
static SYSROOT: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
    let rustc = dove_os::paths::find_program("rustc")?;
    let output = process::run(
        process::hidden(rustc).args(["--print", "sysroot"]),
        None,
        &Cancel::new(),
    )
    .ok()?;
    output.success.then(|| PathBuf::from(output.stdout.trim()))
});

fn rust_sysroot() -> Option<PathBuf> {
    SYSROOT.clone()
}

/// How to install the missing tools on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// "rustup component add llvm-tools", for the progress row.
    pub display: String,
    /// What it installs, for the row's label ("LLVM tools").
    pub what: &'static str,
}

/// LLVM as each package manager names it.
const LLVM: dove_os::open::Package =
    dove_os::open::Package { name: "LLVM", winget: "LLVM.LLVM", brew: "llvm", apt: "llvm", dnf: "llvm", pacman: "llvm", zypper: "llvm" };

/// A way to install `missing`: rustup's `llvm-tools` when only the
/// disassembler is missing (it has no llvm-mca), else the full LLVM through
/// the package manager (winget, Homebrew). `None` when none can do it
/// without a password (Linux distributions need `sudo`).
pub fn install_plan(missing: &[Tool]) -> Option<InstallPlan> {
    if missing.is_empty() {
        return None;
    }
    let needs_full = missing.iter().any(|tool| *tool != Tool::Objdump);
    if !needs_full && let Some(rustup) = dove_os::paths::find_program("rustup") {
        return Some(InstallPlan {
            program: rustup,
            args: vec!["component".into(), "add".into(), "llvm-tools".into()],
            display: "rustup component add llvm-tools".into(),
            what: "LLVM tools",
        });
    }
    let install = dove_os::open::install_command(&LLVM, true).filter(|install| !install.needs_password())?;
    Some(InstallPlan { display: install.to_string(), program: install.program, args: install.args, what: "LLVM" })
}

/// What to tell the user when [`install_plan`] has nothing.
pub fn manual_install_hint() -> String {
    match dove_os::open::install_command(&LLVM, true) {
        Some(install) => format!("Install LLVM with `{install}`"),
        None => "Install LLVM from https://releases.llvm.org".to_owned(),
    }
}

/// The host CPU llvm-mca models with `-mcpu=native` ("alderlake"), from
/// `llvm-mca --version`.
pub fn host_cpu(mca: &Path) -> Option<String> {
    static CPU: OnceLock<Option<String>> = OnceLock::new();
    CPU.get_or_init(|| {
        let output = process::run(process::hidden(mca).arg("--version"), None, &Cancel::new()).ok()?;
        output
            .stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix("Host CPU:").map(|cpu| cpu.trim().to_owned()))
            .filter(|cpu| !cpu.is_empty())
    })
    .clone()
}

/// A CPU name as people say it: "alderlake" is "Alder Lake", "znver4" is
/// "Zen 4", "apple-m1" is "Apple M1".
pub fn cpu_label(cpu: &str) -> String {
    let known = [
        ("alderlake", "Alder Lake"),
        ("raptorlake", "Raptor Lake"),
        ("meteorlake", "Meteor Lake"),
        ("arrowlake", "Arrow Lake"),
        ("arrowlake-s", "Arrow Lake"),
        ("lunarlake", "Lunar Lake"),
        ("pantherlake", "Panther Lake"),
        ("sapphirerapids", "Sapphire Rapids"),
        ("emeraldrapids", "Emerald Rapids"),
        ("graniterapids", "Granite Rapids"),
        ("icelake-client", "Ice Lake"),
        ("icelake-server", "Ice Lake SP"),
        ("tigerlake", "Tiger Lake"),
        ("rocketlake", "Rocket Lake"),
        ("cascadelake", "Cascade Lake"),
        ("cooperlake", "Cooper Lake"),
        ("cannonlake", "Cannon Lake"),
        ("skylake", "Skylake"),
        ("skylake-avx512", "Skylake-X"),
        ("broadwell", "Broadwell"),
        ("haswell", "Haswell"),
        ("ivybridge", "Ivy Bridge"),
        ("sandybridge", "Sandy Bridge"),
        ("x86-64", "x86-64"),
        ("x86-64-v2", "x86-64-v2"),
        ("x86-64-v3", "x86-64-v3"),
        ("x86-64-v4", "x86-64-v4"),
    ];
    if let Some((_, label)) = known.iter().find(|(name, _)| *name == cpu) {
        return (*label).to_owned();
    }
    if let Some(version) = cpu.strip_prefix("znver") {
        return format!("Zen {version}");
    }
    if let Some(version) = cpu.strip_prefix("bdver") {
        return format!("Bulldozer {version}");
    }
    // apple-m1, neoverse-n1, cortex-a76: words capitalised.
    cpu.split('-')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_labels() {
        assert_eq!(cpu_label("alderlake"), "Alder Lake");
        assert_eq!(cpu_label("znver4"), "Zen 4");
        assert_eq!(cpu_label("apple-m1"), "Apple M1");
        assert_eq!(cpu_label("neoverse-n1"), "Neoverse N1");
    }

    #[test]
    fn rustup_only_installs_the_disassembler() {
        // With llvm-mca missing, rustup's llvm-tools (which lacks it) is no plan.
        if let Some(plan) = install_plan(&[Tool::Objdump, Tool::Mca]) {
            assert_ne!(plan.display, "rustup component add llvm-tools");
        }
        assert_eq!(install_plan(&[]), None);
    }
}
