//! Profiles recorded for real on the development machine (a CPU-bound
//! program whose `hot_spin` does ten times the work of `cold_spin`), and a
//! test that records one afresh.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

use dove_profile::{
    Profile,
    analysis::{CallTree, Filter, StackWeights, func_lines, func_stats, timeline},
    record::{self, Backend, Event, Target},
    tools::{self, Tool},
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}

fn hottest(profile: &Profile) -> (String, f64) {
    let weights = StackWeights::new(profile, &Filter::default());
    let stats = func_stats(profile, &weights);
    let top = stats[0];
    (profile.funcs[top.func as usize].name.clone(), top.self_weight / weights.total)
}

/// `samply record --save-only --unstable-presymbolicate` of a C++ build of
/// the program, on Linux (WSL 2) with perf events.
#[test]
fn samply_profile_finds_the_hot_function() {
    let profile = dove_profile::load(&fixture("samply-linux-hot.json.gz")).unwrap();
    assert_eq!(profile.source, Some(dove_profile::Source::Samply));
    assert_eq!(profile.name, "hot");
    assert_eq!(profile.samples.len(), 821);
    // 1 ms between samples.
    assert_eq!(profile.interval, 1e6);
    let (name, share) = hottest(&profile);
    assert_eq!(name, "hot_spin(unsigned long)");
    assert!(share > 0.6, "hot_spin has {share} of the samples");
    // Symbolicated from the sidecar, with the source file.
    let hot = profile.funcs.iter().find(|func| func.name == name).unwrap();
    assert_eq!(hot.file.as_deref(), Some(Path::new("/tmp/sp/hot.cpp")));
    assert_eq!(profile.modules[hot.module.unwrap() as usize].name, "hot");
    // main calls it.
    let weights = StackWeights::new(&profile, &Filter::default());
    let tree = CallTree::top_down(&profile, &weights);
    let main = tree.nodes.iter().position(|node| node.func.is_some_and(|f| profile.funcs[f as usize].name == "main")).unwrap();
    assert!(tree.nodes[main].children.iter().any(|child| {
        tree.nodes[*child as usize].func.is_some_and(|f| profile.funcs[f as usize].name == name)
    }));
    assert_eq!(timeline(&profile, 50, None).len(), 50);
}

/// `go test -cpuprofile` of the Go port of the program.
#[test]
fn go_pprof_finds_the_hot_function_and_its_lines() {
    let profile = dove_profile::load(&fixture("go-hot.pprof")).unwrap();
    assert_eq!(profile.source, Some(dove_profile::Source::Pprof));
    let (name, share) = hottest(&profile);
    assert_eq!(name, "example.com/hot.HotSpin");
    assert!(share > 0.6, "HotSpin has {share} of the samples");
    let weights = StackWeights::new(&profile, &Filter::default());
    let func = profile.funcs.iter().position(|func| func.name == name).unwrap() as u32;
    let (lines, total) = func_lines(&profile, &weights, func);
    assert!(total > 0.);
    // The loop body (hot.go lines 6 to 9) is where the time went.
    let hottest_line = lines.iter().max_by(|a, b| a.total.total_cmp(&b.total)).unwrap();
    assert!((6..=9).contains(&hottest_line.line), "{lines:?}");
    assert!(profile.funcs[func as usize].file.as_ref().unwrap().ends_with("hot.go"));
}

/// Build `fixtures/hot.rs`, record it with samply (installed if missing)
/// and check the hot function. On Windows samply records through ETW:
/// approve the administrator prompt, or run the test elevated.
#[test]
#[ignore = "records for real: needs samply (installed on demand) and, on Windows, administrator approval"]
fn records_a_real_profile_with_samply() {
    let dir = std::env::temp_dir().join(format!("dove-profile-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join(if cfg!(windows) { "hot.exe" } else { "hot" });
    let status = Command::new("rustc")
        .args(["-O", "-g", "-o"])
        .arg(&exe)
        .arg(fixture("hot.rs"))
        .status()
        .expect("rustc runs");
    assert!(status.success());

    let samply = Tool::Samply.find().unwrap_or_else(|| {
        tools::install(Tool::Samply, &|progress| eprintln!("{progress:?}"), &AtomicBool::new(false))
            .expect("samply installs")
    });
    let target = Target::Launch {
        program: exe.clone(),
        args: Vec::new(),
        cwd: dir.clone(),
    };
    let recording = record::start(&target, Backend::Samply, Some(&samply), &dir).expect("samply starts");
    let path = loop {
        match recording.events.recv_timeout(Duration::from_secs(300)).expect("samply reports") {
            Event::Line(line) => eprintln!("{line}"),
            Event::Recording => eprintln!("recording"),
            Event::Processing => eprintln!("processing"),
            Event::Finished(Ok(path)) => break path,
            Event::Finished(Err(failure)) => panic!("{}\n{}", failure.title(), failure.guidance()),
        }
    };
    let profile = dove_profile::load(&path).unwrap();
    let (name, share) = hottest(&profile);
    assert!(name.contains("hot_spin"), "hottest is {name}");
    assert!(share > 0.5, "hot_spin has {share} of the samples");
    eprintln!("hottest: {name} ({:.1}%), {} samples", share * 100., profile.samples.len());
    if dove_profile::has_lines(&profile) {
        let weights = StackWeights::new(&profile, &Filter::default());
        let func = profile.funcs.iter().position(|func| func.name == name).unwrap() as u32;
        let (lines, _) = func_lines(&profile, &weights, func);
        eprintln!("hot lines: {lines:?}");
        assert!(!lines.is_empty());
    }
    let _ = std::fs::remove_dir_all(&dir);
}
