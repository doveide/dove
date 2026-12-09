//! The toolchains installed for the common stacks, with their versions,
//! for an empty project's digest: a new project's first step otherwise goes
//! to `cargo --version`, `python --version`, `node --version`, `cmake
//! --version`, vswhere and so on. Looked up once per process, all at once,
//! each program cut off after [`PROBE_TIMEOUT`].

use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Condvar, LazyLock, Mutex, Once},
    thread,
    time::{Duration, Instant},
};

/// The longest one program may take to say its version.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// One program to ask.
struct Probe {
    /// What the line calls it when it isn't found.
    label: &'static str,
    /// The program, or others standing in for it, in order.
    programs: &'static [&'static str],
    args: &'static [&'static str],
    /// `label version` from its output.
    parse: fn(&str) -> Option<String>,
}

const PROBES: &[Probe] = &[
    Probe {
        label: "cargo",
        programs: &["cargo"],
        args: &["--version"],
        parse: |out| word_after(out, "cargo ").map(|v| format!("cargo {v}")),
    },
    Probe {
        label: "node",
        programs: &["node"],
        args: &["--version"],
        parse: |out| first_word(out).map(|v| format!("node {}", v.trim_start_matches('v'))),
    },
    Probe { label: "npm", programs: &["npm"], args: &["--version"], parse: |out| first_word(out).map(|v| format!("npm {v}")) },
    Probe {
        label: "cmake",
        programs: &["cmake"],
        args: &["--version"],
        parse: |out| word_after(out, "cmake version ").map(|v| format!("cmake {v}")),
    },
    Probe { label: "ninja", programs: &["ninja"], args: &["--version"], parse: |out| first_word(out).map(|v| format!("ninja {v}")) },
    Probe {
        label: "g++",
        programs: &["g++"],
        args: &["--version"],
        parse: |out| {
            out.lines()
                .next()?
                .split_whitespace()
                .last()
                .filter(|v| v.starts_with(|c: char| c.is_ascii_digit()))
                .map(|v| format!("g++ {v}"))
        },
    },
    Probe {
        label: "clang++",
        programs: &["clang++"],
        args: &["--version"],
        parse: |out| word_after(out, "version ").map(|v| format!("clang++ {v}")),
    },
    Probe { label: "go", programs: &["go"], args: &["version"], parse: |out| word_after(out, "go version go").map(|v| format!("go {v}")) },
    Probe { label: "dotnet", programs: &["dotnet"], args: &["--version"], parse: |out| first_word(out).map(|v| format!("dotnet {v}")) },
    Probe {
        label: "java",
        programs: &["java"],
        args: &["-version"],
        parse: |out| word_after(out, "version \"").map(|v| format!("java {}", v.trim_end_matches('"'))),
    },
];

/// The probes' line once they are done (`None` before).
static INSTALLED: LazyLock<(Mutex<Option<String>>, Condvar)> = LazyLock::new(Default::default);
static STARTED: Once = Once::new();

/// Starts looking the toolchains up, once per process.
pub(super) fn start() {
    STARTED.call_once(|| {
        let spawned = thread::Builder::new().name("dove-toolchains".into()).spawn(|| {
            let line = line(&probe_all());
            let (done, ready) = &*INSTALLED;
            *done.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(line);
            ready.notify_all();
        });
        if let Err(error) = spawned {
            log::warn!("can't look up the toolchains: {error}");
        }
    });
}

/// The toolchains line, waiting at most `wait` for the lookup.
pub(super) fn installed(wait: Duration) -> Option<String> {
    start();
    let (done, ready) = &*INSTALLED;
    let guard = done.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (guard, _) = ready.wait_timeout_while(guard, wait, |line| line.is_none()).unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.clone()
}

/// What one probe found: its `label version`, or its label when missing.
type Found = Result<String, &'static str>;

/// One lookup to run beside the others; `None` leaves no mark in the line.
type Job<'a> = Box<dyn FnOnce() -> Option<Found> + Send + 'a>;

/// Every probe at once, plus Python (and its pytest) and Visual Studio's
/// C++ tools on Windows, which cmake finds off `PATH`: what each found.
fn probe_all() -> Vec<Found> {
    let started = Instant::now();
    let mut jobs: Vec<Job> = PROBES
        .iter()
        .map(|probe| -> Job {
            Box::new(move || {
                Some(probe.programs.iter().find_map(|name| run(name, probe.args)).and_then(|out| (probe.parse)(&out)).ok_or(probe.label))
            })
        })
        .collect();
    jobs.insert(1, Box::new(|| Some(python())));
    jobs.push(Box::new(|| visual_studio().map(Ok)));
    let found = side_by_side(jobs).into_iter().flatten().collect();
    log::debug!("toolchains looked up in {} ms", started.elapsed().as_millis());
    found
}

/// Runs every job on a thread of its own and returns what each gave, in
/// order; one that panicked counts as `?` not found.
fn side_by_side(jobs: Vec<Job>) -> Vec<Option<Found>> {
    thread::scope(|scope| {
        let running: Vec<_> = jobs.into_iter().map(|job| scope.spawn(job)).collect();
        running.into_iter().map(|handle| handle.join().unwrap_or(Some(Err("?")))).collect()
    })
}

/// `Toolchains on PATH: cargo 1.89.0, python 3.12.1 (pytest 8.3.4), …; not
/// found: go, java.` A C++ compiler counts as missing only when none is.
pub(super) fn line(found: &[Result<String, &'static str>]) -> String {
    let compilers = ["g++", "clang++"];
    let any_compiler = found
        .iter()
        .any(|item| item.as_ref().is_ok_and(|text| compilers.iter().any(|c| text.starts_with(c)) || text.starts_with("Visual Studio")));
    let present: Vec<&str> = found.iter().filter_map(|item| item.as_deref().ok()).collect();
    let mut missing: Vec<&str> =
        found.iter().filter_map(|item| item.as_ref().err().copied()).filter(|label| !compilers.contains(label)).collect();
    if !any_compiler {
        missing.push("a C++ compiler");
    }
    let mut line =
        format!("Toolchains on PATH: {}", if present.is_empty() { "none of the common ones".to_owned() } else { present.join(", ") });
    if !missing.is_empty() {
        line.push_str(&format!("; not found: {}", missing.join(", ")));
    }
    line.push('.');
    line
}

/// `python 3.12.1 (pytest 8.3.4)`: the first Python that answers (not
/// Windows' Store stub), and whether it has pytest.
fn python() -> Result<String, &'static str> {
    for (name, args) in [("python", &[][..]), ("python3", &[][..]), ("py", &["-3"][..])] {
        let version_args: Vec<&str> = args.iter().copied().chain(["--version"]).collect();
        let Some(version) = run(name, &version_args).and_then(|out| word_after(&out, "Python ")) else { continue };
        let pytest_args: Vec<&str> = args.iter().copied().chain(["-m", "pytest", "--version"]).collect();
        let pytest = run(name, &pytest_args).and_then(|out| word_after(&out, "pytest "));
        let shown = if name == "python" { String::from("python") } else { format!("python ({name})") };
        return Ok(match pytest {
            Some(pytest) => format!("{shown} {version} (pytest {pytest})"),
            None => format!("{shown} {version} (no pytest)"),
        });
    }
    Err("python")
}

/// The newest Visual Studio with the C++ tools, which cmake's default
/// generator uses (its compiler is off `PATH` outside a developer prompt).
/// `None` without its installer (always, off Windows).
fn visual_studio() -> Option<String> {
    let installer = dove_os::paths::app_roots()
        .into_iter()
        .map(|root| root.join("Microsoft Visual Studio/Installer/vswhere.exe"))
        .find(|path| path.is_file())?;
    let args = ["-latest", "-products", "*", "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "displayName"];
    let name = output(&installer, &args)?;
    let name = name.lines().next()?.trim();
    (!name.is_empty()).then(|| format!("{name} with C++ (cmake's default generator)"))
}

/// What `program args` prints (stdout and stderr), when it exits in time.
fn run(program: &str, args: &[&str]) -> Option<String> {
    output(&find(program)?, args)
}

fn output(program: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    dove_os::spawn::quiet(&mut command);
    let mut child = command.spawn().ok()?;
    let (stdout, stderr) = (child.stdout.take()?, child.stderr.take()?);
    let read = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.by_ref().take(64 * 1024).read_to_string(&mut text);
            text
        })
    };
    let (out, err) = (read(Box::new(stdout)), read(Box::new(stderr)));
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = format!("{}{}", out.join().unwrap_or_default(), err.join().unwrap_or_default());
    (status.success() || !text.trim().is_empty()).then_some(text)
}

/// `name` on `PATH` (on Windows with `PATHEXT`'s extensions).
fn find(name: &str) -> Option<PathBuf> {
    // Windows' Store stubs (`python.exe` under WindowsApps) are empty
    // reparse points that only open the Store.
    dove_os::paths::programs_in(name, dove_os::paths::path_dirs()).find(|candidate| candidate.metadata().is_ok_and(|meta| meta.len() > 0))
}

fn first_word(text: &str) -> Option<String> {
    text.split_whitespace().next().filter(|word| word.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit())).map(str::to_owned)
}

/// The version after `marker`: digits, dots and the like up to a space.
fn word_after(text: &str, marker: &str) -> Option<String> {
    let at = text.find(marker)? + marker.len();
    let version: String = text[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+')).collect();
    version.starts_with(|c: char| c.is_ascii_digit()).then_some(version)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn versions_are_read_from_what_each_program_prints() {
        let parse = |label: &str, out: &str| PROBES.iter().find(|probe| probe.label == label).and_then(|probe| (probe.parse)(out));
        assert_eq!(parse("cargo", "cargo 1.89.0 (c24e10642 2025-06-23)\n").as_deref(), Some("cargo 1.89.0"));
        assert_eq!(parse("node", "v22.11.0\n").as_deref(), Some("node 22.11.0"));
        assert_eq!(parse("cmake", "cmake version 3.29.2\n\nCMake suite maintained").as_deref(), Some("cmake 3.29.2"));
        assert_eq!(parse("g++", "g++.exe (Rev3, Built by MSYS2 project) 13.2.0\nCopyright").as_deref(), Some("g++ 13.2.0"));
        assert_eq!(parse("clang++", "clang version 17.0.6\nTarget: x86_64").as_deref(), Some("clang++ 17.0.6"));
        assert_eq!(parse("go", "go version go1.22.1 windows/amd64\n").as_deref(), Some("go 1.22.1"));
        assert_eq!(parse("java", "openjdk version \"21.0.2\" 2024-01-16\n").as_deref(), Some("java 21.0.2"));
        assert_eq!(parse("npm", "Python was not found; run without arguments").as_deref(), None);
    }

    #[test]
    fn the_line_names_what_is_there_and_what_is_not() {
        let found = [Ok("cargo 1.89.0".to_owned()), Ok("python 3.12.1 (pytest 8.3.4)".to_owned()), Err("g++"), Err("go"), Err("clang++")];
        assert_eq!(line(&found), "Toolchains on PATH: cargo 1.89.0, python 3.12.1 (pytest 8.3.4); not found: go, a C++ compiler.");
        let studio = [Ok("Visual Studio Community 2022 with C++ (cmake's default generator)".to_owned()), Err("g++")];
        assert_eq!(line(&studio), "Toolchains on PATH: Visual Studio Community 2022 with C++ (cmake's default generator).");
    }

    /// The lookup on this machine: every probe answers, found or not. What
    /// is installed (or answers within [`PROBE_TIMEOUT`] on a loaded CI
    /// runner) is the machine's business.
    #[test]
    fn this_machine_s_toolchains_are_looked_up_in_one_go() {
        let started = Instant::now();
        let found = probe_all();
        let line = line(&found);
        eprintln!("{line} ({} ms)", started.elapsed().as_millis());
        let mut labels: Vec<&str> = PROBES.iter().map(|probe| probe.label).collect();
        labels.insert(1, "python");
        for (label, answer) in labels.iter().zip(&found) {
            match answer {
                Ok(text) => assert!(text.starts_with(label), "{label}: {text}"),
                Err(missing) => assert_eq!(missing, label),
            }
        }
        // Then Visual Studio, when it is there.
        let extra = found.get(labels.len()..).unwrap_or_default();
        assert!(found.len() >= labels.len() && extra.len() <= 1, "{found:?}");
        assert!(extra.iter().all(|studio| studio.as_ref().is_ok_and(|text| text.starts_with("Visual Studio"))), "{found:?}");
        assert!(line.starts_with("Toolchains on PATH: "), "{line}");
    }

    /// No job finishes until all have started, so run one after another
    /// the first would wait out its whole minute and report it.
    #[test]
    fn probes_run_side_by_side() {
        const JOBS: usize = 4;
        let started = (Mutex::new(0_usize), Condvar::new());
        let jobs: Vec<Job> = (0..JOBS)
            .map(|index| -> Job {
                let (count, all_started) = &started;
                Box::new(move || {
                    let mut count = count.lock().unwrap();
                    *count += 1;
                    all_started.notify_all();
                    let (count, _) = all_started.wait_timeout_while(count, Duration::from_secs(60), |count| *count < JOBS).unwrap();
                    Some(if *count == JOBS { Ok(format!("job {index}")) } else { Err("a job that ran alone") })
                })
            })
            .collect();
        let expected: Vec<_> = (0..JOBS).map(|index| Some(Ok(format!("job {index}")))).collect();
        assert_eq!(side_by_side(jobs), expected);
    }
}
