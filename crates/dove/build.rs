use std::process::Command;

/// `git rev-parse <args>` in this crate, trimmed; `None` without git.
fn rev_parse(args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("rev-parse").args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `git log -1 --format=<fmt>` in this crate, single-line trimmed; `None` without git.
fn git_log(fmt: &str) -> Option<String> {
    let output = Command::new("git").args(["log", "-1", &format!("--format={fmt}")]).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).lines().next().unwrap_or_default().trim().to_string())
        .filter(|text| !text.is_empty())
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
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("licenses.rs");
    println!("cargo:rerun-if-changed=../../Cargo.lock");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let target = std::env::var("TARGET").unwrap_or_default();
    let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let release = std::env::var("PROFILE").is_ok_and(|profile| profile == "release");
    let mut packages: Vec<(String, String, String)> = Vec::new();
    for network in ["--offline", "--locked"].into_iter().take(if release { 2 } else { 1 }) {
        let output = Command::new(&cargo)
            .args(["metadata", "--format-version", "1", network, "--filter-platform", &target, "--manifest-path"])
            .arg(&manifest)
            .output();
        match output {
            Ok(output) if output.status.success() => match serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                Ok(meta) => packages = dependencies(&meta),
                Err(err) => println!("cargo:warning=licenses: cargo metadata's output didn't parse: {err}"),
            },
            Ok(output) => {
                println!("cargo:warning=licenses: cargo metadata {network} failed: {}", String::from_utf8_lossy(&output.stderr).trim())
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
    std::fs::write(&out, code).expect("writing licenses.rs");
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

fn main() {
    write_licenses();
    println!("cargo:rerun-if-changed=../../assets/brand/dove-dark.ico");
    // The commit dove was built from, for crash logs (src/crash.rs). HEAD's
    // reflog changes with every commit and checkout of this worktree.
    if let Some(git_dir) = rev_parse(&["--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={git_dir}/HEAD");
        println!("cargo:rerun-if-changed={git_dir}/logs/HEAD");
    }
    let commit = rev_parse(&["--short", "HEAD"]).unwrap_or_else(|| "unknown commit".into());
    println!("cargo:rustc-env=DOVE_COMMIT={commit}");
    let commit_subject = git_log("%s").unwrap_or_default();
    println!("cargo:rustc-env=DOVE_COMMIT_SUBJECT={commit_subject}");
    let commit_date = git_log("%cs").unwrap_or_default();
    println!("cargo:rustc-env=DOVE_COMMIT_DATE={commit_date}");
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
