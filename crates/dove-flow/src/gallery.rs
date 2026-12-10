//! The templates the Flows page offers ("Start from a template", "From Dove
//! 9"): each a small, real flow with the words its card and preview show
//! (what it does, its category, how it works step by step). Agents use the
//! user's own models by role (`@worker`, `@reviewer`, …: Settings › Agents,
//! "Who does what") unless the template is about particular models
//! (Second opinion, Reverse a function).

use std::collections::BTreeMap;

use crate::model::{
    AgentLimits, AgentNode, Ask, Builtin, Condition, Flow, FlowId, FlowLimits, Graph, McpGrant, McpGrants, Node, NodeId, NodeKind, PortId,
    PortRef, Schedule, ToolGrants, Wire, WireId, WireKind,
};

/// One template as the gallery shows it.
pub struct Gallery {
    /// `fix-failing-tests`; recorded in [`Flow::template`].
    pub id: &'static str,
    pub name: &'static str,
    /// The gallery card's two lines.
    pub blurb: &'static str,
    /// The Flows page's shorter card line.
    pub short: &'static str,
    /// One of [`CATEGORIES`].
    pub category: &'static str,
    /// "How it works", in order.
    pub steps: &'static [&'static str],
    build: fn() -> Flow,
}

/// The gallery's filters after All, in order.
pub const CATEGORIES: &[&str] = &["Fix and test", "Review", "Port", "Understand", "On a schedule", "Reverse engineering"];

pub const GALLERY: &[Gallery] = &[
    Gallery {
        id: "fix-failing-tests",
        name: "Fix failing tests",
        blurb: "Tester finds why a test fails, Worker fixes the code, tests run again.",
        short: "Tester finds the cause, Worker fixes it, tests run again.",
        category: "Fix and test",
        steps: &[
            "Tester runs the tests and works out why one fails.",
            "Worker fixes the code, not the test.",
            "Tests run again. If they still fail, back to Tester, at most 3 times.",
            "You get a report with the change to keep or undo.",
        ],
        build: fix_failing_tests,
    },
    Gallery {
        id: "review-a-pull-request",
        name: "Review a pull request",
        blurb: "When a PR opens: Reviewer reads it, a check looks for unsafe code, comments go on GitHub.",
        short: "Reviewer reads a new pull request; comments go on GitHub.",
        category: "Review",
        steps: &[
            "A pull request opens on GitHub.",
            "Reviewer reads the change and writes what should change.",
            "A quick check asks whether anything in it is unsafe.",
            "The review goes on the pull request as a comment.",
        ],
        build: review_a_pull_request,
    },
    Gallery {
        id: "port-a-file",
        name: "Port a file",
        blurb: "Translate a file into another language and keep its tests passing.",
        short: "Translate a file into another language and keep its tests passing.",
        category: "Port",
        steps: &[
            "Reader goes through the file and its tests and says what it does.",
            "Porter writes it in the other language, tests too.",
            "Tests run. If they fail, back to Porter, at most 3 times.",
            "You get a report with the change to keep or undo.",
        ],
        build: port_a_file,
    },
    Gallery {
        id: "nightly-updates",
        name: "Nightly updates",
        blurb: "On a schedule: bump dependencies, build, open a pull request if it passes.",
        short: "On a schedule: bump dependencies, build, open a pull request.",
        category: "On a schedule",
        steps: &[
            "Every night at 2:00, while Dove is open.",
            "Updater bumps the dependencies to their newest compatible versions.",
            "The project builds. If it passes, a pull request opens.",
            "You get a report either way.",
        ],
        build: nightly_updates,
    },
    Gallery {
        id: "explain-a-codebase",
        name: "Explain a codebase",
        blurb: "Readers go through each folder at once; a writer sums it all up.",
        short: "Readers go through each folder at once; a writer sums it up.",
        category: "Understand",
        steps: &[
            "Writer splits the project into folders.",
            "Four Readers go through them at once and note what each does.",
            "Writer sums the notes up into one explanation.",
            "You get it in the task's chat.",
        ],
        build: explain_a_codebase,
    },
    Gallery {
        id: "second-opinion",
        name: "Second opinion",
        blurb: "Two models answer at the same time; a third compares them and picks.",
        short: "Two models answer at the same time; a third compares them and picks.",
        category: "Review",
        steps: &[
            "Your question goes to two models at once.",
            "Each answers on its own, without seeing the other.",
            "Judge waits for both, compares them and picks the better one.",
            "You get the pick and why.",
        ],
        build: second_opinion,
    },
    Gallery {
        id: "reverse-a-function",
        name: "Reverse a function",
        blurb: "IDA or Ghidra pulls it out, a strong model explains it, a cheap one rewrites it.",
        short: "IDA pulls it out, a strong model explains it, a cheap one rewrites it.",
        category: "Reverse engineering",
        steps: &[
            "Analyst pulls the function out with IDA and decompiles it.",
            "Reverser explains what it does from that alone, and may ask Analyst for more.",
            "Coder rewrites it as readable code.",
            "You get a report with the code to keep or undo.",
        ],
        build: reverse_a_function,
    },
    Gallery {
        id: "write-docs-for-changes",
        name: "Write docs for changes",
        blurb: "After each merge: write or update docs for what changed, ask you, then open a PR.",
        short: "After each merge: update the docs, ask you, open a pull request.",
        category: "Understand",
        steps: &[
            "A pull request merges.",
            "Writer writes or updates the docs for what it changed.",
            "Dove asks you before anything leaves your computer.",
            "A pull request with the docs opens.",
        ],
        build: write_docs_for_changes,
    },
    Gallery {
        id: "triage-new-issues",
        name: "Triage new issues",
        blurb: "When an issue opens on GitHub: read it, find the likely code, label it, suggest a fix.",
        short: "Read a new issue, find the likely code, label it, suggest a fix.",
        category: "Fix and test",
        steps: &[
            "An issue opens on GitHub.",
            "Reader reads it and picks a label.",
            "Finder looks for the code it's about and suggests a fix.",
            "The label goes on the issue; you get the suggestion.",
        ],
        build: triage_new_issues,
    },
];

/// The gallery template `id` as a new flow (no id; the store sets it).
pub fn gallery(id: &str) -> Option<Flow> {
    let entry = GALLERY.iter().find(|entry| entry.id == id)?;
    let mut flow = (entry.build)();
    flow.id = FlowId::default();
    flow.rev = 0;
    flow.name = entry.name.into();
    flow.summary = entry.short.into();
    flow.template = Some(id.into());
    Some(flow)
}

// The templates.

fn fix_failing_tests() -> Flow {
    let mut g = Builder::new();
    g.node("trigger", 0., NodeKind::OnPrompt);
    g.agent("tester", 1., agent("Tester", "@runner", "Runs the tests and works out why one fails.", &[Builtin::Terminal]));
    g.agent("worker", 2., agent("Worker", "@worker", "Fixes the code, not the test.", &[Builtin::EditFiles, Builtin::Terminal]));
    g.node("tests", 3., NodeKind::RunTests { title: "Run tests".into(), filter: None, command: None });
    g.node("report", 4., g.report());
    g.starts("trigger", "tester");
    g.next("tester.then", "worker.start");
    g.data("tester.result", "worker.inputs");
    g.next("worker.then", "tests.check");
    g.data("worker.result", "report.results");
    g.next("tests.yes", "report.report");
    g.retry("tests.no", "tester.start", 3);
    g.flow(FlowLimits { budget: Some(2.0), max_agents: 2, max_depth: 1, on_budget: Default::default() })
}

fn review_a_pull_request() -> Flow {
    let mut g = Builder::new();
    g.node("trigger", 0., NodeKind::OnPullRequest { branch: None });
    g.agent("reviewer", 1., agent("Reviewer", "@reviewer", "Reads the pull request and writes what should change.", &[Builtin::Terminal]));
    g.node(
        "safe",
        2.,
        NodeKind::Branch {
            condition: Condition::Judge { question: "Is this change free of unsafe code?".into(), model: "@runner".into() },
        },
    );
    g.name("safe", "Safe?");
    g.node(
        "comment",
        3.,
        NodeKind::RunCommand { title: "Comment".into(), command: "gh pr comment {pr} --body \"{input}\"".into(), timeout_secs: None },
    );
    g.starts("trigger", "reviewer");
    g.next("reviewer.then", "safe.check");
    g.data("reviewer.result", "safe.value");
    g.next("safe.yes", "comment.run");
    g.next("safe.no", "comment.run");
    g.data("reviewer.result", "comment.input");
    g.flow(FlowLimits { budget: Some(1.0), max_agents: 1, max_depth: 1, on_budget: Default::default() })
}

fn port_a_file() -> Flow {
    let mut g = Builder::new();
    g.node("trigger", 0., NodeKind::OnPrompt);
    g.agent("reader", 1., agent("Reader", "@runner", "Reads the file and its tests and says what it does.", &[]));
    g.agent(
        "porter",
        2.,
        agent("Porter", "@worker", "Writes the file in the other language, its tests too.", &[Builtin::EditFiles, Builtin::Terminal]),
    );
    g.node("tests", 3., NodeKind::RunTests { title: "Run tests".into(), filter: None, command: None });
    g.node("report", 4., g.report());
    g.starts("trigger", "reader");
    g.next("reader.then", "porter.start");
    g.data("reader.result", "porter.inputs");
    g.next("porter.then", "tests.check");
    g.data("porter.result", "report.results");
    g.next("tests.yes", "report.report");
    g.retry("tests.no", "porter.start", 3);
    g.flow(FlowLimits { budget: Some(3.0), max_agents: 2, max_depth: 1, on_budget: Default::default() })
}

fn nightly_updates() -> Flow {
    let mut g = Builder::new();
    g.node("trigger", 0., NodeKind::OnSchedule { schedule: Schedule::Daily { at: "02:00".into() } });
    g.agent(
        "updater",
        1.,
        agent(
            "Updater",
            "@runner",
            "Bumps the dependencies to their newest compatible versions.",
            &[Builtin::EditFiles, Builtin::Terminal],
        ),
    );
    g.node("build", 2., NodeKind::Build { title: "Build".into(), check_only: false });
    g.node("pr", 3., NodeKind::OpenPullRequest { title: "Update dependencies".into(), draft: false });
    g.node("report", 4., g.report());
    g.starts("trigger", "updater");
    g.next("updater.then", "build.check");
    g.next("build.yes", "pr.open");
    g.next("pr.then", "report.report");
    g.next("build.no", "report.report");
    g.data("updater.result", "report.results");
    g.flow(FlowLimits { budget: Some(1.0), max_agents: 1, max_depth: 1, on_budget: Default::default() })
}

fn explain_a_codebase() -> Flow {
    let mut g = Builder::new();
    g.node("trigger", 0., NodeKind::OnPrompt);
    g.agent(
        "reader",
        1.,
        AgentNode {
            limits: AgentLimits { copies: 4, ..AgentLimits::default() },
            ..agent("Reader", "@runner", "Reads one folder and notes what it does.", &[])
        },
    );
    g.lead(
        "writer",
        2.,
        agent("Writer", "@lead", "Splits the project into folders, then sums the Readers' notes up into one explanation.", &[]),
    );
    g.node("report", 3., g.report());
    g.starts("trigger", "writer");
    g.wire(WireKind::HandsWorkTo, "writer.hands", "reader.task");
    g.next("writer.then", "report.report");
    g.data("writer.result", "report.results");
    g.flow(FlowLimits { budget: Some(3.0), max_agents: 5, max_depth: 1, on_budget: Default::default() })
}

fn second_opinion() -> Flow {
    let mut g = Builder::new();
    g.node("trigger", 0., NodeKind::OnPrompt);
    g.node("both", 1., NodeKind::Parallel { lanes: 2 });
    g.agent_at("a", [2. * STEP, 0.], agent("Answer A", "anthropic/claude-opus-5-5", "Answers on its own.", &[]));
    g.agent_at("b", [2. * STEP, 2. * ROW], agent("Answer B", "openai/gpt-5", "Answers on its own.", &[]));
    g.node("wait", 3., NodeKind::WaitForAll { inputs: 2 });
    g.agent("judge", 4., agent("Judge", "google/gemini-3-pro", "Compares both answers and picks the better one, saying why.", &[]));
    g.node("report", 5., g.report());
    g.next("trigger.then", "both.start");
    g.wire(WireKind::HandsWorkTo, "trigger.task", "both.task");
    g.wire(WireKind::HandsWorkTo, "both.a", "a.task");
    g.wire(WireKind::HandsWorkTo, "both.b", "b.task");
    g.data("a.result", "wait.a");
    g.data("b.result", "wait.b");
    g.next("wait.then", "judge.start");
    g.data("wait.all", "judge.inputs");
    g.next("judge.then", "report.report");
    g.data("judge.result", "report.results");
    g.flow(FlowLimits { budget: Some(1.0), max_agents: 3, max_depth: 1, on_budget: Default::default() })
}

fn reverse_a_function() -> Flow {
    let mut g = Builder::new();
    g.node("trigger", 0., NodeKind::OnPrompt);
    let ida = McpGrants::Some(BTreeMap::from([("ida".to_owned(), McpGrant::All)]));
    g.agent(
        "analyst",
        1.,
        AgentNode {
            tools: ToolGrants { builtin: Default::default(), mcp: ida },
            ..agent("Analyst", "deepseek/deepseek-v4", "Pulls the function out with IDA and decompiles it.", &[])
        },
    );
    g.agent(
        "reverser",
        2.,
        agent("Reverser", "anthropic/claude-opus-5-5", "Explains what the function does, from the decompiled code alone.", &[]),
    );
    g.agent(
        "coder",
        3.,
        agent("Coder", "deepseek/deepseek-v4", "Rewrites the function as readable code.", &[Builtin::EditFiles, Builtin::Terminal]),
    );
    g.node("report", 4., g.report());
    g.starts("trigger", "analyst");
    g.next("analyst.then", "reverser.start");
    g.data("analyst.result", "reverser.inputs");
    g.next("reverser.then", "coder.start");
    g.data("reverser.result", "coder.inputs");
    g.next("coder.then", "report.report");
    g.data("coder.result", "report.results");
    let talk = g.wire(WireKind::CanTalk, "reverser.talk", "analyst.talk");
    g.wires[talk].ask = Some(Ask { purpose: "to decompile more".into(), max: 5, both_ways: false });
    g.flow(FlowLimits { budget: Some(2.0), max_agents: 3, max_depth: 1, on_budget: Default::default() })
}

fn write_docs_for_changes() -> Flow {
    let mut g = Builder::new();
    g.node("trigger", 0., NodeKind::OnMerge { branch: None });
    g.agent(
        "writer",
        1.,
        agent("Writer", "@worker", "Writes or updates the docs for what the merge changed.", &[Builtin::EditFiles, Builtin::Terminal]),
    );
    g.node("ask", 2., NodeKind::ask_me_first("Open a pull request with these docs?"));
    g.node("pr", 3., NodeKind::OpenPullRequest { title: "Update the docs".into(), draft: false });
    g.starts("trigger", "writer");
    g.next("writer.then", "ask.ask");
    g.data("writer.result", "ask.context");
    g.next("ask.approved", "pr.open");
    g.flow(FlowLimits { budget: Some(0.5), max_agents: 1, max_depth: 1, on_budget: Default::default() })
}

fn triage_new_issues() -> Flow {
    let mut g = Builder::new();
    g.node("trigger", 0., NodeKind::OnIssue { label: None });
    g.agent(
        "reader",
        1.,
        AgentNode {
            instructions: "Answer with one label name only, one the repository already has.".into(),
            ..agent("Reader", "@runner", "Reads the issue and picks a label for it.", &[Builtin::Terminal])
        },
    );
    g.agent("finder", 2., agent("Finder", "@worker", "Finds the code the issue is likely about and suggests a fix.", &[]));
    g.node(
        "label",
        3.,
        NodeKind::RunCommand { title: "Label".into(), command: "gh issue edit {issue} --add-label \"{input}\"".into(), timeout_secs: None },
    );
    g.node("report", 4., g.report());
    g.starts("trigger", "reader");
    g.next("reader.then", "finder.start");
    g.wire(WireKind::HandsWorkTo, "trigger.task", "finder.task");
    g.data("reader.result", "label.input");
    g.next("finder.then", "label.run");
    g.next("label.then", "report.report");
    g.data("finder.result", "report.results");
    g.flow(FlowLimits { budget: Some(0.5), max_agents: 2, max_depth: 1, on_budget: Default::default() })
}

// Building blocks.

/// Columns and rows of the laid-out graph, in world units.
const STEP: f32 = 232.;
const ROW: f32 = 120.;

fn agent(role: &str, model: &str, purpose: &str, builtin: &[Builtin]) -> AgentNode {
    AgentNode {
        role: role.into(),
        model: model.into(),
        purpose: purpose.into(),
        tools: ToolGrants { builtin: builtin.iter().copied().collect(), mcp: McpGrants::default() },
        ..AgentNode::default()
    }
}

struct Builder {
    nodes: Vec<Node>,
    wires: Vec<Wire>,
    base: Flow,
}

impl Builder {
    fn new() -> Self {
        let base = crate::templates::template("blank").expect("the blank template");
        Self { nodes: Vec::new(), wires: Vec::new(), base }
    }

    /// The blank template's Report to you.
    fn report(&self) -> NodeKind {
        self.base.graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::ReportToYou(_))).expect("a report").kind.clone()
    }

    fn node(&mut self, id: &str, column: f32, kind: NodeKind) {
        self.nodes.push(Node::new(NodeId::new(id), [column * STEP, ROW], kind));
    }

    /// The title node `id` shows instead of its kind's.
    fn name(&mut self, id: &str, name: &str) {
        if let Some(node) = self.nodes.iter_mut().find(|node| node.id.as_str() == id) {
            node.name = name.into();
        }
    }

    fn agent(&mut self, id: &str, column: f32, agent: AgentNode) {
        self.node(id, column, NodeKind::Agent(agent));
    }

    fn agent_at(&mut self, id: &str, at: [f32; 2], agent: AgentNode) {
        self.nodes.push(Node::new(NodeId::new(id), at, NodeKind::Agent(agent)));
    }

    fn lead(&mut self, id: &str, column: f32, agent: AgentNode) {
        self.node(id, column, NodeKind::TeamLead(agent));
    }

    /// Adds a wire; returns its index.
    fn wire(&mut self, kind: WireKind, from: &str, to: &str) -> usize {
        let id = WireId::new(format!("w{}", self.wires.len() + 1));
        self.wires.push(Wire::new(id, kind, port(from), port(to)));
        self.wires.len() - 1
    }

    fn next(&mut self, from: &str, to: &str) {
        self.wire(WireKind::RunsNext, from, to);
    }

    fn data(&mut self, from: &str, to: &str) {
        self.wire(WireKind::Results, from, to);
    }

    fn retry(&mut self, from: &str, to: &str, times: u8) {
        let ix = self.wire(WireKind::RunsNext, from, to);
        self.wires[ix].retry = Some(times);
    }

    /// The trigger starts `agent` with the task.
    fn starts(&mut self, trigger: &str, agent: &str) {
        self.next(&format!("{trigger}.then"), &format!("{agent}.start"));
        self.wire(WireKind::HandsWorkTo, &format!("{trigger}.task"), &format!("{agent}.task"));
    }

    fn flow(self, limits: FlowLimits) -> Flow {
        let graph = Graph { nodes: self.nodes, wires: self.wires, ..self.base.graph.clone() };
        Flow { limits, graph, ..self.base }
    }
}

/// `n4.no` → node `n4`, port `no`.
fn port(end: &str) -> PortRef {
    let (node, port) = end.split_once('.').expect("node.port");
    PortRef { node: NodeId::new(node), port: PortId::new(port) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Severity, validate};

    /// Every template is a flow with no errors, its wires as the ports
    /// make them, and the words its card shows.
    #[test]
    fn every_template_is_a_valid_flow() {
        assert_eq!(GALLERY.len(), 9);
        for entry in GALLERY {
            let flow = gallery(entry.id).unwrap();
            let errors: Vec<_> = validate(&flow).into_iter().filter(|problem| problem.severity == Severity::Error).collect();
            assert!(errors.is_empty(), "{}: {errors:#?}", entry.id);
            for wire in &flow.graph.wires {
                assert_eq!(
                    crate::ports::connect(&Graph { wires: Vec::new(), ..flow.graph.clone() }, &flow.swarms, &wire.from, &wire.to),
                    Ok(wire.kind),
                    "{}: {wire:?}",
                    entry.id
                );
            }
            assert!(CATEGORIES.contains(&entry.category), "{}", entry.id);
            assert_eq!(flow.template.as_deref(), Some(entry.id));
            assert_eq!(flow.name, entry.name);
            assert!(!entry.steps.is_empty());
        }
        assert!(gallery("nope").is_none());
    }

    /// The design's own flow: Reverser asks Analyst, which finished before
    /// it started, and that's fine (the runtime resumes Analyst to answer).
    #[test]
    fn asking_an_agent_that_already_finished_is_no_problem() {
        let flow = gallery("reverse-a-function").unwrap();
        assert_eq!(validate(&flow), []);
    }
}
