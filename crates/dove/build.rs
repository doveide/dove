use std::process::Command;

/// `git rev-parse <args>` in this crate, trimmed; `None` without git.
fn rev_parse(args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("rev-parse").args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn main() {
    println!("cargo:rerun-if-changed=../../assets/brand/dove-dark.ico");
    // The commit dove was built from, for crash logs (src/crash.rs). HEAD's
    // reflog changes with every commit and checkout of this worktree.
    if let Some(git_dir) = rev_parse(&["--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={git_dir}/HEAD");
        println!("cargo:rerun-if-changed={git_dir}/logs/HEAD");
    }
    let commit = rev_parse(&["--short", "HEAD"]).unwrap_or_else(|| "unknown commit".into());
    println!("cargo:rustc-env=DOVE_COMMIT={commit}");
    // `cfg(automation)`: where the automation server runs (src/automation).
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    println!("cargo:rustc-check-cfg=cfg(automation)");
    if matches!(target_os.as_str(), "windows" | "macos") {
        println!("cargo:rustc-cfg=automation");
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
