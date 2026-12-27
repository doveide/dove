//! Zero-token multi-agent fault localization (`p-ddmin`) wired into Flow orchestration.
//!
//! When a parallel squad or fleet merges `K >= 2` isolated worker worktrees
//! (`own_worktree: true`) and a downstream `RunTests` / `Build` gate fails,
//! [`localize_with_oracle`] / [`localize_in_temp_workspace`] combines:
//! 1. [`PatchStore`] (content-addressed base + per-worker overlays with LCS 3-way merge),
//! 2. [`RepoGraph`] (`file_deps` multi-language import edges via Tree-sitter), and
//! 3. [`PatchPoset::localize`] (ideal-preserving lattice delta debugging)
//!
//! to pinpoint the exact culprit worker (or minimal multi-agent semantic-interference
//! antichain) in `O(H + log W)` deterministic probes and **0 LLM tokens** before waking
//! the Integrator on retry.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use dove_llm::AbortSignal;

use crate::tools::graph::{
    ddmin::PatchPoset,
    index::get_or_build,
    patch::{Patch, PatchStore},
};

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// Default per-probe wall-clock timeout for `p-ddmin` test commands.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(60);
/// How often a running probe checks `try_wait`, `abort`, and its deadline.
const PROBE_POLL: Duration = Duration::from_millis(25);

/// Result of deterministic `p-ddmin` fault localization over parallel worker patches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalizationResult {
    /// Exact culprit worker patch ID(s): size 1 for a single faulty worker, or size >= 2
    /// for a minimal multi-agent semantic-interference antichain.
    pub culprits: Vec<String>,
    /// Minimal failing downward-closed ideal `I*` (culprits plus required dependencies).
    pub minimal_ideal: Vec<String>,
    /// Number of deterministic oracle probes executed (0 LLM tokens).
    pub probes: usize,
    /// Number of candidate parallel worker patches searched.
    pub total_workers: usize,
    /// Wall time spent localizing, in milliseconds.
    pub elapsed_ms: u64,
    /// Concise prompt-ready diagnostic block prepended to retry feedback.
    pub diagnostic_block: String,
}

/// Whether automatic `p-ddmin` localization on parallel `RunTests` failures is enabled.
/// Enabled by default; set `DOVE_EXP_PDDMIN=0` / `off` to disable.
pub fn pddmin_enabled() -> bool {
    !matches!(std::env::var("DOVE_EXP_PDDMIN").ok().as_deref().map(str::trim), Some("0" | "off" | "false"))
}

/// Format a compact, deterministic diagnostic block for the Integrator / retry prompt.
pub fn format_diagnostic_block(
    culprits: &[String],
    minimal_ideal: &[String],
    probes: usize,
    total_workers: usize,
    elapsed_ms: u64,
) -> String {
    let kind =
        if culprits.len() <= 1 { "Single faulty worker isolated" } else { "Minimal multi-agent semantic interference antichain isolated" };
    let culprit_list = culprits.join(", ");
    let ideal_list = minimal_ideal.join(", ");
    format!(
        "[P-DDMIN FAULT LOCALIZATION — 0 LLM tokens]\n\
         {kind}: {culprit_list}\n\
         Minimal failing patch ideal ({} of {total_workers} workers): {ideal_list}\n\
         Deterministic probes: {probes} ({elapsed_ms} ms) — fix the culprit worker(s) above directly without rewriting clean workers.",
        minimal_ideal.len()
    )
}

/// Pure in-memory `p-ddmin` fault localization over `worker_patches` applied onto `base_files`.
///
/// `test_fails(merged_files)` must return `true` iff the test suite FAILS on `merged_files`.
/// Returns `None` if fewer than 2 patches were provided, if `base_files` already fails,
/// or if the full merged set does not reproduce the failure.
pub fn localize_with_oracle<F>(
    repo_root: Option<&Path>,
    base_files: BTreeMap<String, Vec<u8>>,
    worker_patches: Vec<Patch>,
    mut test_fails: F,
) -> Option<LocalizationResult>
where
    F: FnMut(&BTreeMap<String, Vec<u8>>) -> bool,
{
    if worker_patches.len() < 2 {
        return None;
    }
    let t0 = Instant::now();
    let total_workers = worker_patches.len();
    let mut store = PatchStore::from_base(base_files.clone());
    for patch in worker_patches {
        store.record(patch);
    }
    if let Some(root) = repo_root {
        let graph = get_or_build(root, false);
        store.infer_deps_from_graph(&graph);
    }

    let all_ids: BTreeSet<String> = store.patches().keys().cloned().collect();
    // Precondition check: base must pass and full merged ideal must fail.
    if test_fails(&base_files) {
        return None;
    }
    let full = store.apply_subset(&all_ids);
    if !full.conflicts.is_empty() || !test_fails(&full.files) {
        return None;
    }

    let deps: BTreeMap<String, BTreeSet<String>> = store.patches().iter().map(|(id, p)| (id.clone(), p.deps.clone())).collect();
    let poset = PatchPoset::new(deps);
    let report = poset.localize(&all_ids, |ideal| {
        let merged = store.apply_subset(ideal);
        if !merged.conflicts.is_empty() {
            return true;
        }
        test_fails(&merged.files)
    });

    let culprits: Vec<String> = report.culprits.into_iter().collect();
    let minimal_ideal: Vec<String> = report.minimal_ideal.into_iter().collect();
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let diagnostic_block = format_diagnostic_block(&culprits, &minimal_ideal, report.probes, total_workers, elapsed_ms);
    Some(LocalizationResult { culprits, minimal_ideal, probes: report.probes, total_workers, elapsed_ms, diagnostic_block })
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Materialize each downward-closed patch ideal into a clean temporary staging copy of
/// `repo_root` (excluding build/VCS artifacts) and run `test_command` to isolate failing
/// parallel workers at **0 LLM tokens**.
///
/// Each shell probe is bounded by `probe_timeout` and observes `abort`, terminating the
/// child process group immediately on timeout or cancellation.
pub fn localize_in_temp_workspace(
    repo_root: &Path,
    base_files: BTreeMap<String, Vec<u8>>,
    worker_patches: Vec<Patch>,
    test_command: &str,
    max_probes: usize,
    probe_timeout: Duration,
    abort: &AbortSignal,
) -> Option<LocalizationResult> {
    if worker_patches.len() < 2 || test_command.trim().is_empty() || abort.is_aborted() {
        return None;
    }

    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = std::env::temp_dir().join(format!("dove-pddmin-{}-{seq}", std::process::id()));
    let _guard = TempDirGuard(staging.clone());
    if copy_source_tree(repo_root, &staging).is_err() || abort.is_aborted() {
        return None;
    }

    // Collect every file path touched (created, modified, or deleted) by any worker so we
    // can cleanly restore or remove files between probes.
    let mut tracked_paths: BTreeSet<String> = base_files.keys().cloned().collect();
    for p in &worker_patches {
        tracked_paths.extend(p.files.keys().cloned());
    }

    // Reuse an existing shared Cargo target dir if configured; otherwise keep one incremental
    // target dir inside staging so probes reuse compiled dependencies.
    let target_dir = std::env::var("DOVE_SHARED_CARGO_TARGET_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| staging.join(".pddmin-target").to_string_lossy().into_owned());

    let mut probes_run = 0usize;
    let probe_limit = max_probes.max(2);
    let mut halted = false;

    let result = localize_with_oracle(Some(repo_root), base_files, worker_patches, |candidate_files| {
        if halted || abort.is_aborted() {
            halted = true;
            return false;
        }
        if probes_run >= probe_limit {
            halted = true;
            return false;
        }
        probes_run += 1;

        for rel in &tracked_paths {
            if Path::new(rel).is_absolute() || rel.split(['/', '\\']).any(|seg| seg == "..") {
                return false;
            }
            let dst = staging.join(rel);
            match candidate_files.get(rel) {
                Some(bytes) => {
                    if let Some(parent) = dst.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if fs::write(&dst, bytes).is_err() {
                        return false;
                    }
                }
                None => {
                    let _ = fs::remove_file(&dst);
                }
            }
        }

        match run_shell_command(&staging, test_command, &target_dir, probe_timeout, abort) {
            ProbeOutcome::Passed => false,
            ProbeOutcome::Failed => true,
            ProbeOutcome::TimedOut | ProbeOutcome::Aborted => {
                halted = true;
                false
            }
        }
    });
    if halted || abort.is_aborted() { None } else { result }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeOutcome {
    Passed,
    Failed,
    TimedOut,
    Aborted,
}

fn run_shell_command(cwd: &Path, command: &str, cargo_target_dir: &str, timeout: Duration, abort: &AbortSignal) -> ProbeOutcome {
    if abort.is_aborted() {
        return ProbeOutcome::Aborted;
    }
    let mut cmd = crate::tools::bash::shell().command(command);
    dove_os::spawn::quiet(&mut cmd);
    dove_os::spawn::own_group(&mut cmd);
    cmd.current_dir(cwd).env("CARGO_TARGET_DIR", cargo_target_dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => return ProbeOutcome::Failed,
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return if status.success() { ProbeOutcome::Passed } else { ProbeOutcome::Failed },
            Ok(None) => {}
            Err(_) => {
                dove_os::process::kill_tree(child.id());
                let _ = child.wait();
                return ProbeOutcome::Failed;
            }
        }
        if abort.is_aborted() {
            dove_os::process::kill_tree(child.id());
            let _ = child.wait();
            return ProbeOutcome::Aborted;
        }
        if Instant::now() >= deadline {
            dove_os::process::kill_tree(child.id());
            let _ = child.wait();
            return ProbeOutcome::TimedOut;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(left.min(PROBE_POLL));
    }
}

fn should_skip_dir(name: &str) -> bool {
    matches!(name, ".git" | "target" | ".flock-target" | ".pddmin-target" | "node_modules" | ".worktrees" | "dist" | "build")
}

fn copy_source_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let ty = entry.file_type()?;
        if ty.is_dir() {
            if should_skip_dir(&name_str) {
                continue;
            }
            copy_source_tree(&entry.path(), &dst.join(&name))?;
        } else if ty.is_file() {
            fs::copy(entry.path(), dst.join(&name))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(id: &str, deps: &[&str], files: &[(&str, &str)]) -> Patch {
        Patch {
            id: id.into(),
            deps: deps.iter().map(|s| (*s).into()).collect(),
            files: files.iter().map(|(k, v)| ((*k).into(), Some(v.as_bytes().to_vec()))).collect(),
        }
    }

    fn delete_patch(id: &str, deps: &[&str], deleted: &[&str]) -> Patch {
        Patch {
            id: id.into(),
            deps: deps.iter().map(|s| (*s).into()).collect(),
            files: deleted.iter().map(|k| ((*k).into(), None)).collect(),
        }
    }

    #[test]
    fn pddmin_isolates_single_culprit_and_two_worker_interference_with_graph_deps() {
        let base = BTreeMap::from([
            ("src/core.rs".to_owned(), b"pub fn base() -> i32 { 1 }\n".to_vec()),
            ("src/a.rs".to_owned(), b"pub fn a() -> i32 { 1 }\n".to_vec()),
            ("src/b.rs".to_owned(), b"pub fn b() -> i32 { 1 }\n".to_vec()),
            ("src/c.rs".to_owned(), b"pub fn c() -> i32 { 1 }\n".to_vec()),
            ("src/d.rs".to_owned(), b"pub fn d() -> i32 { 1 }\n".to_vec()),
        ]);

        // Case 1: 8 parallel workers, only `w6` introduces a subtle bug (`BUG_MARKER`).
        let mut workers = Vec::new();
        for i in 1..=8 {
            let file = format!("src/mod_{i}.rs");
            let body = if i == 6 { "pub fn f() -> i32 { /* BUG_MARKER */ -1 }\n" } else { "pub fn f() -> i32 { 42 }\n" };
            workers.push(patch(&format!("worker-{i}"), &[], &[(&file, body)]));
        }
        let res = localize_with_oracle(None, base.clone(), workers, |files| {
            files.values().any(|bytes| std::str::from_utf8(bytes).is_ok_and(|s| s.contains("BUG_MARKER")))
        })
        .expect("single culprit should localize");
        assert_eq!(res.culprits, vec!["worker-6".to_owned()]);
        assert!(res.probes <= 6, "O(log W) expected <= 6 probes for 8 workers, got {}", res.probes);
        assert!(res.diagnostic_block.contains("worker-6"));
        assert!(res.diagnostic_block.contains("0 LLM tokens"));

        // Case 2: 2-worker semantic interference (w2 + w5 individually pass, fail ONLY together).
        let interference_workers = vec![
            patch("worker-1", &[], &[("src/a.rs", "pub fn a() -> i32 { 10 }\n")]),
            patch("worker-2", &[], &[("src/b.rs", "pub fn b() -> i32 { /* PROTO_V2 */ 20 }\n")]),
            patch("worker-3", &[], &[("src/c.rs", "pub fn c() -> i32 { 30 }\n")]),
            patch("worker-4", &[], &[("src/d.rs", "pub fn d() -> i32 { 40 }\n")]),
            patch("worker-5", &[], &[("src/core.rs", "pub fn base() -> i32 { /* EXPECT_V1 */ 1 }\n")]),
        ];
        let res2 = localize_with_oracle(None, base, interference_workers, |files| {
            let has_v2 = files.get("src/b.rs").and_then(|b| std::str::from_utf8(b).ok()).is_some_and(|s| s.contains("PROTO_V2"));
            let has_v1 = files.get("src/core.rs").and_then(|b| std::str::from_utf8(b).ok()).is_some_and(|s| s.contains("EXPECT_V1"));
            has_v2 && has_v1
        })
        .expect("interference pair should localize");
        assert_eq!(res2.culprits, vec!["worker-2".to_owned(), "worker-5".to_owned()]);
        assert!(res2.diagnostic_block.contains("semantic interference"));
    }

    #[test]
    fn pddmin_real_cargo_test_isolates_failing_worker_and_interference_at_zero_llm_tokens() {
        let root = std::env::temp_dir().join(format!("dove-pddmin-cargo-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _root_guard = TempDirGuard(root.clone());
        fs::create_dir_all(root.join("src")).expect("create src");

        let cargo_toml = "[package]\nname = \"pddmin_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
        let lib_rs = "\
pub mod math;
pub mod billing;
pub mod format;
pub mod auth;

#[cfg(test)]
mod tests {
    #[test]
    fn check_all_modules() {
        assert_eq!(crate::math::add(2, 3), 5);
        assert_eq!(crate::billing::total_cents(100, 10), 110);
        assert_eq!(crate::format::tag(\"ok\"), \"[ok]\");
        assert!(crate::auth::valid_token(\"tok_123\"));
    }
}
";
        let math_base = "pub fn add(a: i32, b: i32) -> i32 { a + b }\n";
        let billing_base = "pub fn total_cents(sub: i32, tax: i32) -> i32 { sub + tax }\n";
        let format_base = "pub fn tag(s: &str) -> String { format!(\"[{s}]\") }\n";
        let auth_base = "pub fn valid_token(t: &str) -> bool { t.starts_with(\"tok_\") }\n";

        fs::write(root.join("Cargo.toml"), cargo_toml).unwrap();
        fs::write(root.join("src/lib.rs"), lib_rs).unwrap();
        fs::write(root.join("src/math.rs"), math_base).unwrap();
        fs::write(root.join("src/billing.rs"), billing_base).unwrap();
        fs::write(root.join("src/format.rs"), format_base).unwrap();
        fs::write(root.join("src/auth.rs"), auth_base).unwrap();

        let base_files = BTreeMap::from([
            ("src/math.rs".to_owned(), math_base.as_bytes().to_vec()),
            ("src/billing.rs".to_owned(), billing_base.as_bytes().to_vec()),
            ("src/format.rs".to_owned(), format_base.as_bytes().to_vec()),
            ("src/auth.rs".to_owned(), auth_base.as_bytes().to_vec()),
        ]);

        // 4 parallel isolated workers: workers 1, 2, 4 are clean; worker-3 introduces a subtle tax sign bug!
        let worker_patches = vec![
            patch("worker-1-math", &[], &[("src/math.rs", "pub fn add(a: i32, b: i32) -> i32 { a.saturating_add(b) }\n")]),
            patch("worker-2-format", &[], &[("src/format.rs", "pub fn tag(s: &str) -> String { format!(\"[{}]\", s.trim()) }\n")]),
            patch("worker-3-billing", &[], &[("src/billing.rs", "pub fn total_cents(sub: i32, tax: i32) -> i32 { sub - tax }\n")]),
            patch(
                "worker-4-auth",
                &[],
                &[("src/auth.rs", "pub fn valid_token(t: &str) -> bool { t.len() > 4 && t.starts_with(\"tok_\") }\n")],
            ),
        ];

        let base_files_clone = base_files.clone();
        let worker_patches_clone = worker_patches.clone();
        let abort = AbortSignal::default();
        let res = localize_in_temp_workspace(&root, base_files, worker_patches, "cargo test --quiet", 12, DEFAULT_PROBE_TIMEOUT, &abort)
            .expect("real cargo test p-ddmin should isolate worker-3-billing");
        assert_eq!(res.culprits, vec!["worker-3-billing".to_owned()]);
        assert!(res.probes <= 4, "expected <= 4 real cargo test probes for 4 workers, got {}", res.probes);
        eprintln!(
            "[P-DDMIN REAL CARGO TEST E2E] culprits={:?} probes={} elapsed={}ms (0 LLM tokens)",
            res.culprits, res.probes, res.elapsed_ms
        );

        // Exhausting `max_probes` mid-search must return `None` instead of accusing clean workers.
        let exhausted = localize_in_temp_workspace(
            &root,
            base_files_clone,
            worker_patches_clone,
            "cargo test --quiet",
            2,
            DEFAULT_PROBE_TIMEOUT,
            &abort,
        );
        assert!(exhausted.is_none(), "probe budget exhaustion must return None, got {exhausted:?}");
    }

    #[test]
    fn pddmin_handles_file_deletions_in_oracle_and_temp_workspace() {
        let base = BTreeMap::from([("required.txt".to_owned(), b"must exist\n".to_vec()), ("other.txt".to_owned(), b"base\n".to_vec())]);
        let workers =
            vec![patch("worker-clean", &[], &[("other.txt", "updated\n")]), delete_patch("worker-deleter", &[], &["required.txt"])];
        // In-memory oracle: fails when `required.txt` is deleted.
        let res = localize_with_oracle(None, base.clone(), workers.clone(), |files| !files.contains_key("required.txt"))
            .expect("deleter should localize");
        assert_eq!(res.culprits, vec!["worker-deleter".to_owned()]);

        // Real temp workspace: simulate post-merge tree where `required.txt` is already deleted on disk!
        let root = std::env::temp_dir().join(format!("dove-pddmin-delete-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _root_guard = TempDirGuard(root.clone());
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("other.txt"), "updated\n").unwrap();
        let abort = AbortSignal::default();
        let test_cmd = match crate::tools::bash::shell().kind {
            crate::tools::bash::ShellKind::Bash => "test -f required.txt",
            crate::tools::bash::ShellKind::PowerShell => "if (Test-Path required.txt) { exit 0 } else { exit 1 }",
        };
        let res = localize_in_temp_workspace(&root, base, workers, test_cmd, 8, DEFAULT_PROBE_TIMEOUT, &abort)
            .expect("temp workspace p-ddmin should isolate deleting worker");
        assert_eq!(res.culprits, vec!["worker-deleter".to_owned()]);
    }

    #[test]
    fn pddmin_bounds_hanging_probe_with_timeout_and_honors_abort_signal() {
        let root = std::env::temp_dir().join(format!("dove-pddmin-timeout-abort-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let _root_guard = TempDirGuard(root.clone());
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.txt"), "1\n").unwrap();
        fs::write(root.join("b.txt"), "1\n").unwrap();
        let base = BTreeMap::from([("a.txt".to_owned(), b"1\n".to_vec()), ("b.txt".to_owned(), b"1\n".to_vec())]);
        let workers = vec![patch("w1", &[], &[("a.txt", "2\n")]), patch("w2", &[], &[("b.txt", "2\n")])];
        let sleep_cmd = match crate::tools::bash::shell().kind {
            crate::tools::bash::ShellKind::Bash => "sleep 30",
            crate::tools::bash::ShellKind::PowerShell => "Start-Sleep -Seconds 30",
        };

        // 1. Timeout bounds a hanging test command and kills the child promptly.
        let abort = AbortSignal::default();
        let t0 = Instant::now();
        let timed_out = localize_in_temp_workspace(&root, base.clone(), workers.clone(), sleep_cmd, 8, Duration::from_millis(200), &abort);
        assert!(timed_out.is_none(), "timed-out probe must return None");
        assert!(t0.elapsed() < Duration::from_secs(10), "timeout should kill child promptly, took {:?}", t0.elapsed());

        // 2. AbortSignal cancels an in-flight probe promptly without waiting for timeout.
        let cancel = AbortSignal::default();
        let cancel_bg = cancel.clone();
        let trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            cancel_bg.abort();
        });
        let t1 = Instant::now();
        let cancelled = localize_in_temp_workspace(&root, base, workers, sleep_cmd, 8, Duration::from_secs(30), &cancel);
        trigger.join().unwrap();
        assert!(cancelled.is_none(), "aborted probe must return None");
        assert!(t1.elapsed() < Duration::from_secs(10), "abort should kill child promptly, took {:?}", t1.elapsed());
    }
}
