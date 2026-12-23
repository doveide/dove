use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
};

/// The workspace's path dependencies live in `crates/*` and the local
/// patches in `vendor/*` or `vendor/*/*`. Watch manifests, not directories
/// full of sources: edits to those sources don't change the license graph.
fn license_inputs() -> Vec<PathBuf> {
    let mut inputs: Vec<_> = ["../../Cargo.toml", "../../Cargo.lock", "../../.cargo", "build.rs"].into_iter().map(PathBuf::from).collect();
    fn manifests(dir: &Path, depth: usize, inputs: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("reading local dependency directories") {
            let entry = entry.expect("reading local dependency directory entry");
            if entry.file_type().expect("reading local dependency file type").is_dir() {
                let path = entry.path();
                let manifest = path.join("Cargo.toml");
                if manifest.is_file() {
                    inputs.push(manifest);
                } else if depth > 1 {
                    manifests(&path, depth - 1, inputs);
                }
            }
        }
    }
    manifests(Path::new(".."), 1, &mut inputs);
    manifests(Path::new("../../vendor"), 2, &mut inputs);
    inputs.sort_unstable();
    inputs
}

fn license_key(target: &str, features: &[&str]) -> String {
    let mut hash = DefaultHasher::new();
    (target, features).hash(&mut hash);
    for path in license_inputs() {
        println!("cargo:rerun-if-changed={}", path.display());
        path.hash(&mut hash);
        if path.is_file() {
            fs::read(path).expect("reading license input").hash(&mut hash);
        }
    }
    // Cargo accepts both config filenames; the directory watch detects a
    // config being added even if it did not exist on the previous build.
    for config in ["../../.cargo/config", "../../.cargo/config.toml"] {
        fs::read(config).ok().hash(&mut hash);
    }
    format!("{:016x}", hash.finish())
}

/// Every package dove is built from (its normal and build dependencies,
/// for this target, other than the workspace's own crates), with its
/// version and license, from `cargo metadata`, for Settings › About Dove ›
/// Licenses: `$OUT_DIR/licenses.rs` holds `PACKAGES: &[(name, version,
/// license)]`, sorted by name. Empty when cargo can't say, which fails a
/// release build: a packaged dove must carry the list. `--offline` also
/// needs the dev-dependencies, which building dove alone never downloads:
/// the packaging scripts run `cargo fetch --locked` first, and a release
/// build without them (`cargo run --release` in a fresh clone) asks again
/// online, which downloads them.
fn write_licenses() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let licenses = out.join("licenses.rs");
    let stamp = out.join("licenses.key");
    let target = std::env::var("TARGET").expect("cargo sets TARGET");
    let features: Vec<_> = [
        (cfg!(feature = "default"), "dove/default"),
        (cfg!(feature = "dev-logins"), "dove/dev-logins"),
        (cfg!(feature = "voice"), "dove/voice"),
    ]
    .into_iter()
    .filter_map(|(enabled, name)| enabled.then_some(name))
    .collect();
    let key = license_key(&target, &features);
    if licenses.is_file() && fs::read_to_string(&stamp).is_ok_and(|previous| previous == key) {
        return;
    }
    if stamp.exists() {
        fs::remove_file(&stamp).expect("invalidating licenses cache");
    }

    let cargo = std::env::var_os("CARGO").expect("cargo sets CARGO");
    let release = std::env::var("PROFILE").is_ok_and(|profile| profile == "release");
    let selected = features.join(",");
    let mut packages: Vec<(String, String, String)> = Vec::new();
    for offline in [true, false].into_iter().take(if release { 2 } else { 1 }) {
        let mut command = Command::new(&cargo);
        command.args(["metadata", "--format-version", "1", "--locked", "--filter-platform", &target, "--no-default-features"]);
        if offline {
            command.arg("--offline");
        }
        if !selected.is_empty() {
            command.arg("--features").arg(&selected);
        }
        let output = command.output();
        match output {
            Ok(output) if output.status.success() => match serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                Ok(meta) => packages = dependencies(&meta),
                Err(err) => println!("cargo:warning=licenses: cargo metadata's output didn't parse: {err}"),
            },
            Ok(output) => {
                let mode = if offline { "--locked --offline" } else { "--locked" };
                println!("cargo:warning=licenses: cargo metadata {mode} failed: {}", String::from_utf8_lossy(&output.stderr).trim())
            }
            Err(err) => println!("cargo:warning=licenses: could not run cargo metadata: {err}"),
        }
        if !packages.is_empty() {
            break;
        }
    }
    if packages.is_empty() && release {
        panic!(
            "licenses: no package list for Settings \u{203a} About Dove \u{203a} Licenses (see the warnings above). Run `cargo fetch --locked`, then build again."
        );
    }
    let mut code = String::from("pub const PACKAGES: &[(&str, &str, &str)] = &[\n");
    for (name, version, license) in &packages {
        code.push_str(&format!("    ({name:?}, {version:?}, {license:?}),\n"));
    }
    code.push_str("];\n");
    fs::write(&licenses, code).expect("writing licenses.rs");
    if !packages.is_empty() {
        fs::write(stamp, key).expect("writing licenses cache key");
    }
}

/// The packages the `dove` package depends on, other than the workspace's.
fn dependencies(meta: &serde_json::Value) -> Vec<(String, String, String)> {
    use std::collections::{BTreeSet, HashMap};
    let packages: HashMap<&str, &serde_json::Value> =
        meta["packages"].as_array().into_iter().flatten().filter_map(|package| Some((package["id"].as_str()?, package))).collect();
    let nodes: HashMap<&str, &serde_json::Value> =
        meta["resolve"]["nodes"].as_array().into_iter().flatten().filter_map(|node| Some((node["id"].as_str()?, node))).collect();
    let members: BTreeSet<&str> = meta["workspace_members"].as_array().into_iter().flatten().filter_map(|id| id.as_str()).collect();
    let Some(root) = packages.values().find(|package| package["name"] == "dove").and_then(|package| package["id"].as_str()) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::from([root]);
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        for dep in nodes.get(id).and_then(|node| node["deps"].as_array()).into_iter().flatten() {
            let used = dep["dep_kinds"].as_array().into_iter().flatten().any(|kind| kind["kind"] != "dev");
            if let Some(pkg) = dep["pkg"].as_str().filter(|_| used)
                && seen.insert(pkg)
            {
                stack.push(pkg);
            }
        }
    }
    let mut out: Vec<(String, String, String)> = seen
        .into_iter()
        .filter(|id| !members.contains(id))
        .filter_map(|id| packages.get(id))
        .map(|package| {
            let text = |key: &str| package[key].as_str().unwrap_or_default().to_string();
            let license = package["license"].as_str().map_or_else(|| "see its source".to_string(), str::to_string);
            (text("name"), text("version"), license)
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `2026-02-28` as `Feb 28`; `None` when it isn't a date.
fn month_and_day(date: &str) -> Option<String> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut parts = date.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    let (month, day) = (month.parse::<usize>().ok()?, day.parse::<u32>().ok()?);
    let valid = parts.next().is_none() && year.len() == 4 && year.parse::<u32>().is_ok() && (1..=31).contains(&day);
    Some(format!("{} {day}", MONTHS.get(month.checked_sub(1)?).filter(|_| valid)?))
}

/// Link Apple Clang's static runtime (`libclang_rt.osx.a`) on macOS.
///
/// Objective-C `@available(...)` checks in `transcribe-cpp-sys` (`ggml-metal`)
/// compile to calls to `___isPlatformVersionAtLeast` when
/// `MACOSX_DEPLOYMENT_TARGET` is lower than the checked OS version (e.g. `11.0`
/// in release builds). Because `rustc` links with `-nodefaultlibs`, thin LTO
/// release builds fail with an undefined symbol unless `clang_rt.osx` is
/// linked explicitly.
fn link_macos_clang_rt() {
    println!("cargo:rerun-if-env-changed=CC");
    let env_cc = std::env::var("CC").ok().filter(|value| !value.trim().is_empty());
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(cc) = env_cc.as_deref() {
        candidates.push(cc);
    }
    for fallback in ["clang", "cc"] {
        if !candidates.contains(&fallback) {
            candidates.push(fallback);
        }
    }
    for compiler in candidates {
        let Ok(output) = Command::new(compiler).arg("--print-resource-dir").output() else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let resource_dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if resource_dir.is_empty() {
            continue;
        }
        let darwin_dir = PathBuf::from(resource_dir).join("lib").join("darwin");
        if darwin_dir.join("libclang_rt.osx.a").is_file() {
            println!("cargo:rustc-link-search=native={}", darwin_dir.display());
            println!("cargo:rustc-link-lib=static=clang_rt.osx");
            return;
        }
    }
    println!(
        "cargo:warning=could not locate libclang_rt.osx.a via clang --print-resource-dir; macOS release links with thin LTO may miss ___isPlatformVersionAtLeast"
    );
}

fn main() {
    write_licenses();
    println!("cargo:rerun-if-changed=../../assets/brand/dove-dark.ico");
    // Packaging and release installs supply provenance. Ordinary Cargo builds ignore Git history.
    for (name, fallback) in [("DOVE_COMMIT", "local build"), ("DOVE_COMMIT_SUBJECT", ""), ("DOVE_COMMIT_DATE", "")] {
        println!("cargo:rerun-if-env-changed={name}");
        let value = std::env::var(name).ok();
        let value = value.as_deref().and_then(|value| value.lines().next()).map(str::trim).filter(|value| !value.is_empty());
        println!("cargo:rustc-env={name}={}", value.unwrap_or(fallback));
    }
    // When the bundled prices last changed, for Settings › Spending's
    // "Updated with Dove · Feb 28": the date kept beside them. Not git's: a
    // release is built from a clone with one commit, whose date is the build's.
    println!("cargo:rerun-if-changed=../dove-llm/src/catalog/bundled.date");
    let date = std::fs::read_to_string("../dove-llm/src/catalog/bundled.date").expect("reading bundled.date");
    let prices = match month_and_day(date.trim()) {
        Some(day) => format!("Updated with Dove \u{b7} {day}"),
        None => panic!("bundled.date is {date:?}, not a YYYY-MM-DD date"),
    };
    println!("cargo:rustc-env=DOVE_PRICES_UPDATED={prices}");
    // `cfg(automation)`: where the automation server runs (src/automation):
    // every OS with a dove_os::ipc endpoint.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    println!("cargo:rustc-check-cfg=cfg(automation)");
    if matches!(target_os.as_str(), "windows" | "macos" | "linux") {
        println!("cargo:rustc-cfg=automation");
    }
    // `cfg(frame_tap)`: GPUI's frame tap (a dove patch in the vendored
    // gpui-pre-windows, the only GPUI platform crate that has one), which
    // the automation `record` reads frames from.
    println!("cargo:rustc-check-cfg=cfg(frame_tap)");
    if target_os == "windows" {
        println!("cargo:rustc-cfg=frame_tap");
    }
    if target_os == "macos" {
        link_macos_clang_rt();
    }
    let version = std::env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    if target_os == "windows" {
        let mut resource = winresource::WindowsResource::new();
        // GPUI loads icon resource 1 for its windows; winresource embeds the
        // first icon under that id. The dark variant is the default (Explorer,
        // pinned shortcuts); src/win_icon.rs swaps a running window's icon to
        // match the taskbar theme.
        resource.set_icon("../../assets/brand/dove-dark.ico");
        resource.set("FileDescription", "dove");
        resource.set("ProductName", "dove");
        resource.set("FileVersion", &version);
        resource.set("ProductVersion", &version);
        if let Err(err) = resource.compile() {
            panic!("failed to embed the Windows icon: {err}");
        }
    }
}
