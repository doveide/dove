use super::*;

/// On task → Analyst → Reverser → Branch (no: back to Analyst, at most 2) → Coder → Run tests.
fn flow_file() -> String {
    serde_json::json!({
        "format": "dove-flow", "version": 1, "id": "rev", "name": "Reverse a function",
        "graph": {
            "nodes": [
                {"id": "t", "at": [0, 0], "kind": "onPrompt"},
                {"id": "a", "at": [0, 0], "kind": "agent", "role": "Analyst", "model": "deepseek/v4"},
                {"id": "r", "at": [0, 0], "kind": "agent", "role": "Reverser", "model": "anthropic/opus"},
                {"id": "e", "at": [0, 0], "kind": "branch", "condition": {"type": "judge", "question": "Enough?"}},
                {"id": "c", "at": [0, 0], "kind": "agent", "role": "Coder"},
                {"id": "x", "at": [0, 0], "kind": "runTests", "title": "Run tests"}
            ],
            "wires": [
                {"id": "w1", "kind": "runsNext", "from": {"node": "t", "port": "then"}, "to": {"node": "a", "port": "start"}},
                {"id": "w2", "kind": "results", "from": {"node": "a", "port": "result"}, "to": {"node": "r", "port": "inputs"}},
                {"id": "w3", "kind": "runsNext", "from": {"node": "r", "port": "then"}, "to": {"node": "e", "port": "check"}},
                {"id": "w4", "kind": "runsNext", "from": {"node": "e", "port": "no"}, "to": {"node": "a", "port": "start"}, "retry": 2},
                {"id": "w5", "kind": "runsNext", "from": {"node": "e", "port": "yes"}, "to": {"node": "c", "port": "start"}},
                {"id": "w6", "kind": "runsNext", "from": {"node": "c", "port": "then"}, "to": {"node": "x", "port": "check"}}
            ]
        }
    })
    .to_string()
}

fn head(id: &str, started_at: i64) -> RunHead {
    RunHead {
        id: id.into(),
        flow: FlowId::new("rev"),
        flow_name: "Reverse a function".into(),
        number: 0,
        asked: "reverse crc_update in libz-mod.so".into(),
        by: StartedBy::Task,
        try_run: false,
        session: None,
        started_at,
        flow_file: flow_file(),
        again_from: None,
    }
}

fn node(t: u64, node: &str, mark: Mark, detail: Option<&str>) -> Stamped {
    Stamped { t, ev: Ev::Node { node: node.into(), mark, detail: detail.map(Into::into) } }
}

fn wire(t: u64, wire: &str, label: &str, text: &str) -> Stamped {
    Stamped { t, ev: Ev::Wire { wire: wire.into(), label: label.into(), text: text.into(), files: Vec::new() } }
}

fn spend(t: u64, node: &str, usd: f64) -> Stamped {
    Stamped { t, ev: Ev::Spend { node: Some(node.into()), usd } }
}

/// The design's run #21: Analyst ran twice, Reverser asked it three times,
/// the check said no then yes, and the tests failed.
fn failed_run() -> RunRecord {
    let said = |t, from: &str, to: &str, said, body: &str| Stamped {
        t,
        ev: Ev::Said { from: from.into(), to: to.into(), said, body: body.into() },
    };
    let events = vec![
        node(0, "t", Mark::Done, None),
        wire(0, "w1", "", ""),
        node(1_000, "a", Mark::Running, None),
        Stamped { t: 1_000, ev: Ev::Copy { node: "a".into(), agent: "analyst".into() } },
        Stamped { t: 1_000, ev: Ev::Copy { node: "r".into(), agent: "reverser".into() } },
        wire(61_000, "w2", "result", "Decompiled crc_update.\nline\n"),
        spend(61_000, "a", 0.03),
        node(61_000, "a", Mark::Done, None),
        node(62_000, "r", Mark::Running, None),
        said(130_000, "reverser", "analyst", Said::Question, "decompile crc_table_init"),
        said(140_000, "analyst", "reverser", Said::Answer, "here it is"),
        said(192_000, "reverser", "analyst", Said::Question, "what's at 0x1400A000?"),
        said(200_000, "analyst", "reverser", Said::Answer, "256 dwords"),
        said(245_000, "reverser", "analyst", Said::Question, "xrefs to crc_update"),
        spend(270_000, "r", 0.41),
        node(270_000, "r", Mark::Done, None),
        wire(270_000, "w3", "", ""),
        node(280_000, "e", Mark::Done, Some("no: the table isn't explained")),
        wire(280_000, "w4", "no", ""),
        node(292_000, "a", Mark::Running, None),
        spend(400_000, "a", 0.05),
        node(400_000, "a", Mark::Done, None),
        node(435_000, "e", Mark::Done, Some("yes")),
        wire(435_000, "w5", "yes", ""),
        node(435_000, "c", Mark::Running, None),
        Stamped {
            t: 600_000,
            ev: Ev::Wire { wire: "w6".into(), label: "".into(), text: String::new(), files: vec!["a.rs".into(), "b.rs".into()] },
        },
        spend(600_000, "c", 0.24),
        node(600_000, "c", Mark::Done, None),
        node(616_000, "x", Mark::Failed, Some("2 of 14 failed")),
        Stamped { t: 662_000, ev: Ev::End { outcome: Outcome::Failure { why: "Run tests: 2 of 14 failed".into() }, cost: 0.71 } },
    ];
    RunRecord { head: RunHead { number: 21, ..head("run-21", 1_000) }, events }
}

#[test]
fn a_failed_run_reads_where_it_failed_and_what_each_step_did() {
    let run = failed_run();
    assert_eq!(run.status(false), Status::Failed);
    assert_eq!(run.ended_text(false), ("Failed at Run tests · 2 of 14 failed".to_owned(), Tone::Bad));
    let steps = run.steps();
    let names: Vec<&str> = steps.iter().map(|step| step.name.as_str()).collect();
    assert_eq!(names, ["Analyst", "Reverser", "Branch", "Coder", "Run tests"]);
    let note = |name: &str| steps.iter().find(|step| step.name == name).unwrap().note.clone();
    assert_eq!(note("Analyst"), "ran twice");
    assert_eq!(note("Reverser"), "asked Analyst 3×");
    assert_eq!(note("Branch"), "no, then yes");
    assert_eq!(note("Coder"), "2 files");
    assert_eq!(note("Run tests"), "2 of 14 failed");
    assert_eq!(steps[0].cost, 0.05, "a node's spend is its last total, not a sum");
    assert_eq!(run.took_ms(), 662_000);
    assert_eq!(took(run.took_ms(), false), "11m 02s");
    assert!(run.story().starts_with("Branch sent it back once: the table isn't explained."), "{}", run.story());
    assert!(run.story().ends_with("Run tests: 2 of 14 failed."), "{}", run.story());
}

/// Coder hands its work to Run tests and reads done a moment after Run
/// tests started: running again from Run tests still keeps Coder's work.
#[test]
fn a_step_that_reads_done_after_handing_on_is_kept() {
    let mut run = failed_run();
    let done = run.events.iter().position(|stamped| matches!(&stamped.ev, Ev::Node { node, mark: Mark::Done, .. } if node == "c")).unwrap();
    run.events[done].t = 600_050;
    run.events.insert(done, node(600_000, "x", Mark::Running, None));
    let kept: Vec<String> = kept_before(&run, "x").into_iter().map(|step| step.name).collect();
    assert_eq!(kept, ["Analyst", "Reverser", "Branch", "Coder"]);
}

#[test]
fn replay_moments_and_frames_follow_the_clock() {
    let run = failed_run();
    let titles: Vec<String> = run.moments().iter().map(|moment| moment.title.clone()).collect();
    assert_eq!(titles[0], "Started from a task");
    assert_eq!(titles[1], "Analyst started");
    assert_eq!(titles[2], "Analyst decompiled crc_update");
    assert!(titles.contains(&"Reverser asked Analyst".to_owned()));
    assert!(titles.contains(&"Branch said no".to_owned()));
    assert!(titles.contains(&"Back to Analyst".to_owned()));
    assert!(titles.contains(&"Run tests: 2 of 14 failed".to_owned()));
    let back = run.moments().into_iter().find(|moment| moment.kind == MomentKind::Back).unwrap();
    assert_eq!(back.sub.as_deref(), Some("1 of at most 2"));

    let at = run.frame(192_000);
    assert_eq!(at.marks["r"].0, Mark::Running);
    assert_eq!(at.marks["a"].0, Mark::Done);
    assert_eq!(at.total, 0.03);
    assert!(at.lit.is_empty(), "nothing went through a wire in the last 4 s");
    let looping = run.frame(282_000);
    assert_eq!(looping.back.as_ref().map(|(wire, why)| (wire.as_str(), why.as_str())), Some(("w4", "no: the table isn't explained")));
    assert_eq!(looping.lit, [("w4".to_owned(), "no".to_owned())]);
    assert_eq!(run.frame(410_000).back, None, "the loop's glow ends once its target finished again");

    let question =
        run.events.iter().position(|stamped| matches!(&stamped.ev, Ev::Said { body, .. } if body.contains("0x1400A000"))).unwrap();
    let exchange = run.exchange(question);
    assert_eq!(exchange.len(), 2);
    assert_eq!(exchange[1].2, "256 dwords");
    assert_eq!(run.inputs_by("r", 100_000), [("inputs".to_owned(), "from Analyst · 2 lines".to_owned())]);
}

#[test]
fn live_and_cut_off_runs_read_differently() {
    let mut run = failed_run();
    run.events.truncate(9);
    assert_eq!(run.status(true), Status::Running);
    assert_eq!(run.status(false), Status::Stopped, "dove closed under it");
    assert_eq!(run.ended_text(false).0, "Stopped when dove closed at Reverser");
    run.events.push(Stamped {
        t: 70_000,
        ev: Ev::AskedYou {
            node: "e".into(),
            question: "Right?".into(),
            approval: String::new(),
            shows: Vec::new(),
            back_to: Vec::new(),
            next: None,
            answers: crate::AskAnswers::default(),
            choices: Vec::new(),
            wait_mins: None,
        },
    });
    run.events.push(node(70_000, "e", Mark::NeedsYou, None));
    assert_eq!(run.ended_text(true), ("Waiting for you at Branch".to_owned(), Tone::Needs));
    run.events.push(Stamped { t: 80_000, ev: Ev::Answered { node: "e".into(), answer: "stopped".into(), note: None } });
    run.events.push(node(80_000, "e", Mark::Done, None));
    run.events.push(Stamped { t: 80_000, ev: Ev::End { outcome: Outcome::Stopped, cost: 0.1 } });
    assert_eq!(run.ended_text(true).0, "Stopped by you at Reverser");
}

#[test]
fn stats_filters_and_compare() {
    let failed = failed_run();
    let ok = RunRecord {
        head: RunHead { number: 22, try_run: true, ..head("run-22", 2_000) },
        events: vec![
            node(1_000, "a", Mark::Running, None),
            spend(30_000, "a", 0.03),
            node(30_000, "a", Mark::Done, None),
            node(31_000, "r", Mark::Running, None),
            spend(200_000, "r", 0.29),
            node(200_000, "r", Mark::Done, None),
            node(210_000, "e", Mark::Done, Some("yes")),
            wire(210_000, "w5", "yes", ""),
            node(211_000, "c", Mark::Running, None),
            spend(400_000, "c", 0.20),
            node(400_000, "c", Mark::Done, None),
            node(460_000, "x", Mark::Done, Some("14 pass")),
            Stamped { t: 460_000, ev: Ev::End { outcome: Outcome::Success, cost: 0.52 } },
        ],
    };
    assert_eq!(ok.ended_text(false).0, "Finished · 14 pass");
    let runs = [failed.clone(), ok.clone()];
    let stats = stats(&runs, &|_| false);
    assert_eq!((stats.runs, stats.finished, stats.failed, stats.stopped), (2, 1, 1, 0));
    assert_eq!(stats.typical, Some((0.52, 460_000)));
    let (top, share, model) = stats.top.unwrap();
    assert_eq!((top.as_str(), model.as_str()), ("Reverser", "anthropic/opus"));
    assert!((share - 0.70 / 1.22).abs() < 1e-9);
    assert!(Filter::Tries.matches(&ok, false) && !Filter::Tries.matches(&failed, false));
    assert!(Filter::Failed.matches(&failed, false) && !Filter::Finished.matches(&failed, false));
    assert!(search_matches(&failed, "CRC_update") && search_matches(&failed, "#21") && !search_matches(&failed, "hash"));

    let rows = compare(&failed, &ok);
    let row = |name: &str| rows.iter().find(|row| row.name == name).unwrap().clone();
    assert_eq!(row("Analyst").a, "ran twice · $0.05");
    assert_eq!(row("Analyst").b, "once · $0.03");
    assert!(row("Analyst").differs && !row("Coder").differs);
    assert_eq!(row("Run tests").a_tone, Tone::Bad);
    assert_eq!(compare_note(&failed, &ok), "#21: the table isn't explained; that cost one loop and 3 extra questions.");
    let kept: Vec<String> = kept_before(&failed, "c").into_iter().map(|step| step.name).collect();
    assert_eq!(kept, ["Analyst", "Reverser", "Branch"]);
}

#[test]
fn the_store_numbers_runs_keeps_cut_files_and_forgets_old_ones() {
    let dir = std::env::temp_dir().join(format!("dove-flow-runs-{}", uuid::Uuid::now_v7()));
    let store = RunStore::open(&dir);
    let first = store.begin(head("one", 10 * DAY_MS)).unwrap();
    first.write(5, Ev::Node { node: "a".into(), mark: Mark::Running, detail: None });
    let second = store.begin(head("two", 20 * DAY_MS)).unwrap();
    assert_eq!((first.head.number, second.head.number), (1, 2));
    // A crash mid-line: the line is skipped, the rest kept.
    std::fs::OpenOptions::new().append(true).open(second.path()).unwrap().write_all(b"{\"t\":9,\"ev\":\"no").unwrap();
    let runs = store.list(&FlowId::new("rev"), 21 * DAY_MS);
    assert_eq!(runs.iter().map(|run| run.head.id.as_str()).collect::<Vec<_>>(), ["two", "one"]);
    assert_eq!(runs[1].events.len(), 1);
    assert_eq!(runs[0].events.len(), 0);
    assert_eq!(store.find("one").map(|run| run.head.number), Some(1));
    store.delete(&FlowId::new("rev"), "two").unwrap();
    assert_eq!(store.begin(head("three", 20 * DAY_MS)).unwrap().head.number, 3, "a deleted run's number isn't given again");
    let kept = store.list(&FlowId::new("rev"), (10 + KEEP_DAYS) * DAY_MS + 1);
    assert_eq!(kept.iter().map(|run| run.head.id.as_str()).collect::<Vec<_>>(), ["three"]);
    assert!(store.load(&FlowId::new("rev"), "one").is_none(), "runs past 90 days are deleted");
    assert_eq!(usage(&dir, &FlowId::new("rev"), 20 * DAY_MS), (1, None));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_flows_steps_follow_its_wires_not_its_loops() {
    let flow = crate::parse(&flow_file()).unwrap();
    assert_eq!(steps_of(&flow), ["a", "r", "e", "c", "x"]);
}

#[test]
fn numbers_read_as_the_design() {
    assert_eq!(took(41_000, false), "41s");
    assert_eq!(took(161_000, false), "2m 41s");
    assert_eq!(took(9 * 60_000 + 5_000, true), "9m");
    assert_eq!(took(4_320_000, false), "1h 12m");
    assert_eq!(clock(192_000), "3:12");
    assert_eq!(money(0.004), "<$0.01");
    assert_eq!(money(0.71), "$0.71");
    assert_eq!(excerpt("what's   at\n0x1400A000?", 40), "what's at 0x1400A000?");
    assert_eq!(excerpt("abcdefghij", 5), "abcd…");
    assert_eq!(StartedBy::PrComment { pr: Some(38) }.label(), "PR #38");
}

#[test]
fn a_message_costs_its_nodes_spend_since_its_last_one() {
    let said = |t, body: &str| Stamped {
        t,
        ev: Ev::Said { from: "reverser".into(), to: "analyst".into(), said: Said::Question, body: body.into() },
    };
    let run = RunRecord {
        head: head("run-1", 1_000),
        events: vec![
            node(0, "r", Mark::Running, None),
            Stamped { t: 0, ev: Ev::Copy { node: "r".into(), agent: "reverser".into() } },
            spend(5_000, "r", 0.010),
            said(5_200, "first"),
            said(9_000, "second"),
            spend(9_500, "r", 0.022),
        ],
    };
    let cost = |t| run.said_cost("reverser", t).unwrap_or_default();
    assert!((cost(5_200) - 0.010).abs() < 1e-9, "from the step's start");
    assert!((cost(9_000) - 0.012).abs() < 1e-9, "since its last message");
    assert_eq!(run.said_cost("nobody", 9_000), None);
}

#[test]
fn old_runs_of_every_flow_are_pruned_also_of_flows_no_longer_listed() {
    let dir = std::env::temp_dir().join(format!("dove-flow-runs-{}", uuid::Uuid::now_v7()));
    let store = RunStore::open(&dir);
    let gone = RunHead { flow: FlowId::new("deleted"), ..head("old", DAY_MS) };
    store.begin(gone).unwrap();
    store.begin(head("old-rev", DAY_MS)).unwrap();
    store.begin(head("new-rev", 50 * DAY_MS)).unwrap();
    store.prune((2 + KEEP_DAYS) * DAY_MS);
    assert!(store.find("old").is_none(), "a deleted flow's old run is gone");
    assert!(store.find("old-rev").is_none());
    assert!(store.find("new-rev").is_some(), "a run of the last 90 days is kept");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn runs_starting_at_once_get_different_numbers() {
    let dir = std::env::temp_dir().join(format!("dove-flow-runs-{}", uuid::Uuid::now_v7()));
    let store = RunStore::open(&dir);
    let numbers: Vec<u32> = std::thread::scope(|scope| {
        let store = &store;
        let started: Vec<_> =
            (0..16).map(|n| scope.spawn(move || store.begin(head(&format!("run{n}"), DAY_MS)).unwrap().head.number)).collect();
        started.into_iter().map(|run| run.join().unwrap()).collect()
    });
    let mut sorted = numbers.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, (1..=16).collect::<Vec<u32>>(), "{numbers:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn today_starts_at_midnight_not_a_day_ago() {
    let midnight = 100 * DAY_MS;
    let now = midnight + 9 * 3_600_000;
    let last_night = RunRecord { head: head("late", midnight - 3_600_000), events: Vec::new() };
    let this_morning = RunRecord { head: head("early", midnight + 3_600_000), events: Vec::new() };
    assert!(!Range::Today.contains(&last_night, now, midnight));
    assert!(Range::Today.contains(&this_morning, now, midnight));
    assert!(Range::Week.contains(&last_night, now, midnight));
}
