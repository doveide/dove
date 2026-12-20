//! Microbenchmark for `dove_git::read_state` on a repository with many untracked files.
//!
//! Run with: `cargo run --release -p dove-git --example bench_status`

use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant, SystemTime},
};

fn main() {
    let dir = std::env::temp_dir().join(format!("dove-git-bench-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).expect("create src");
    for i in 0..100 {
        fs::write(dir.join("src").join(format!("mod_{i}.rs")), format!("pub fn f_{i}() -> usize {{ {i} }}\n")).expect("write tracked");
    }
    let git = |args: &[&str]| {
        let status = Command::new("git").args(args).current_dir(&dir).status().expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "bench@dove.local"]);
    git(&["config", "user.name", "Bench"]);
    git(&["add", "src"]);
    git(&["commit", "-q", "-m", "init"]);

    let old_mtime = SystemTime::now() - Duration::from_secs(60);
    let body = "untracked line for benchmark\n".repeat(40);
    let mut untracked_dirs: Vec<PathBuf> = Vec::new();
    for i in 0..2_500 {
        let sub = dir.join("untracked").join(format!("d{}", i / 100));
        if !sub.exists() {
            fs::create_dir_all(&sub).expect("create untracked subdir");
            untracked_dirs.push(sub.clone());
        }
        let path = sub.join(format!("file_{i}.txt"));
        fs::write(&path, &body).expect("write untracked");
        let _ = fs::File::options().write(true).open(&path).and_then(|f| f.set_modified(old_mtime));
    }

    let t0 = Instant::now();
    let cold = dove_git::read_state(&dir).expect("cold read_state");
    let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let iterations = 10;
    let t1 = Instant::now();
    for _ in 0..iterations {
        let state = dove_git::read_state(&dir).expect("warm read_state");
        assert_eq!(state.files.len(), cold.files.len());
    }
    let warm_avg_ms = (t1.elapsed().as_secs_f64() * 1000.0) / f64::from(iterations);

    println!(
        "dove-git read_state (100 tracked, {} untracked): cold = {:.1} ms, warm avg ({}x) = {:.1} ms ({:.2}x faster)",
        cold.files.len(),
        cold_ms,
        iterations,
        warm_avg_ms,
        cold_ms / warm_avg_ms.max(0.01)
    );
    let _ = fs::remove_dir_all(&dir);
}
