//! CI probe for the workspace's dev and profiling debug information.

use std::backtrace::Backtrace;

#[inline(never)]
fn capture() -> (Backtrace, u32) {
    let line = line!() + 1;
    let trace = Backtrace::force_capture();
    (trace, line)
}

fn main() {
    let (trace, line) = capture();
    let trace = format!("{trace}").replace('\\', "/");
    let location = format!("{}:{line}", file!().replace('\\', "/"));
    let found = trace.lines().any(|frame| frame.split(&location).skip(1).any(|suffix| suffix.is_empty() || suffix.starts_with(':')));
    assert!(found, "backtrace is missing {location}:\n{trace}");
    println!("Backtrace contains {location}");

    #[cfg(target_env = "msvc")]
    {
        let pdb = std::env::current_exe().expect("locating profile probe executable").with_extension("pdb");
        assert!(pdb.metadata().is_ok_and(|metadata| metadata.len() > 0), "missing PDB: {}", pdb.display());
        println!("PDB: {}", pdb.display());
    }
}
