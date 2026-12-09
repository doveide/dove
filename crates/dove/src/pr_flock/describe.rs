//! The title and description written for a pull request from a task's run:
//! what the task was asked and what its agent answered, a line per worker
//! with what it handed back, and "Made with dove · N agents · T". Pure but
//! for [`RunFacts::of`] and [`open_for_task`], so it is tested on a
//! recorded run. The Changes view's task review opens it ("Open PR").

use std::time::{Duration, Instant};

use dove_agents::{Item, MessageKind};
use gpui_kit::{App, Entity, Window};

use crate::{agents::AgentSession, panes::agent::flock::plain_line};

/// The longest a "What" paragraph runs.
const WHAT_MAX: usize = 420;
/// The longest a title runs (GitHub shows about this much in lists).
const TITLE_MAX: usize = 72;
/// The longest a worker's line runs.
const CHANGE_MAX: usize = 140;

/// One worker of the run and what it handed back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerFact {
    pub name: String,
    /// Its result's readable line, else its task's first line.
    pub summary: String,
}

/// What a Flock run says about itself, read off its session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunFacts {
    /// The title Flock gave the chat.
    pub title: Option<String>,
    /// The prompt that started the run.
    pub prompt: String,
    /// The lead's last answer.
    pub answer: String,
    pub workers: Vec<WorkerFact>,
    /// From the first worker's start to the last one's end.
    pub elapsed: Option<Duration>,
}

impl RunFacts {
    /// What `session` recorded of its run: the first prompt, the title,
    /// the last answer, each worker's result (else its task's first line)
    /// and how long the workers took.
    pub fn of(session: &AgentSession) -> Self {
        let items = session.items();
        let prompt = items
            .iter()
            .find_map(|item| match item {
                Item::User { text, .. } => Some(text.trim().to_owned()),
                _ => None,
            })
            .unwrap_or_default();
        let answer = items
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::Assistant { text, .. } if !text.trim().is_empty() => Some(text.trim().to_owned()),
                _ => None,
            })
            .unwrap_or_default();
        let workers = session
            .subagents()
            .iter()
            .map(|agent| {
                let result = session
                    .messages()
                    .iter()
                    .rev()
                    .find(|message| message.kind == MessageKind::Result && *message.from == *agent.name)
                    .map(|message| plain_line(&message.body))
                    .filter(|line| line != "done");
                let summary = result
                    .unwrap_or_else(|| agent.task.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default().to_owned());
                WorkerFact { name: agent.name.clone(), summary }
            })
            .collect();
        Self { title: session.has_title().then(|| session.title().to_string()), prompt, answer, workers, elapsed: run_span(session) }
    }
}

/// How long the run took: from the first worker's start to now while any
/// works, else to the last one's end; `None` with no workers.
fn run_span(session: &AgentSession) -> Option<Duration> {
    let spans: Vec<(Instant, Option<Instant>)> = session.subagents().iter().filter_map(|agent| session.subagent_span(&agent.id)).collect();
    let start = spans.iter().map(|(start, _)| *start).min()?;
    let end = if spans.iter().any(|(_, end)| end.is_none()) { Instant::now() } else { spans.iter().filter_map(|(_, end)| *end).max()? };
    Some(end.saturating_duration_since(start))
}

/// Open the pull request sheet for the task `session` ran, from the
/// checkout it worked in, its title and description written from the run.
pub fn open_for_task(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    let session = session.read(cx);
    let (root, facts) = (session.cwd().to_path_buf(), RunFacts::of(session));
    super::sheet::open(root, Some(facts), window, cx);
}

/// `text` cut to `max` characters at a word, with an ellipsis.
fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head).trim_end_matches([',', ';', ':', '.', ' ']);
    format!("{cut}\u{2026}")
}

/// The PR's title: the chat's title, else the prompt's first line.
pub fn title(facts: &RunFacts) -> String {
    let title = facts
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| facts.prompt.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default());
    clip(title.trim_end_matches('.'), TITLE_MAX)
}

/// The first paragraph of prose in Markdown `text` (headings, lists, quotes,
/// code and HTML passed over), its lines joined, cut to `max`.
fn first_paragraph(text: &str, max: usize) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut in_code = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        let prose = !in_code
            && !line.is_empty()
            && !line.starts_with(['#', '-', '*', '>', '<', '|', '!'])
            && !line.split_once(". ").is_some_and(|(number, _)| number.chars().all(|c| c.is_ascii_digit()));
        if prose {
            lines.push(line);
        } else if !lines.is_empty() {
            break;
        }
    }
    clip(&lines.join(" "), max)
}

/// What the run did, from its answer: the first paragraph; one that only
/// leads into a list ("Done:") is followed by the list's items, the lead
/// dropped when it is a single word.
fn what(answer: &str) -> String {
    let lead = first_paragraph(answer, WHAT_MAX);
    if !lead.ends_with(':') {
        return lead;
    }
    let items: Vec<&str> = answer
        .lines()
        .map(str::trim)
        .skip_while(|line| line.starts_with('#') || !line.ends_with(':'))
        .skip(1)
        .skip_while(|line| line.is_empty())
        .map_while(|line| line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")))
        .collect();
    if items.is_empty() {
        return lead;
    }
    let mut out = if lead.contains(' ') { format!("{lead}\n") } else { String::new() };
    out.push_str(&items.iter().map(|item| format!("- {}", item.trim())).collect::<Vec<_>>().join("\n"));
    clip(&out, WHAT_MAX)
}

/// `31 s`, `4 min 10 s`, `1 h 5 min`, as the description's last line says.
pub fn span_words(span: Duration) -> String {
    let secs = span.as_secs().max(1);
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 if secs.is_multiple_of(60) => format!("{} min", secs / 60),
        60..3600 => format!("{} min {} s", secs / 60, secs % 60),
        _ if secs % 3600 / 60 == 0 => format!("{} h", secs / 3600),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

/// The PR's description, in Markdown: `## What` (the lead's answer, else
/// the prompt), `## Changes` (a line per worker), then the dove line.
pub fn description(facts: &RunFacts) -> String {
    let mut what = what(&facts.answer);
    if what.trim().is_empty() {
        what = clip(&facts.prompt, WHAT_MAX);
    }
    let mut out = String::new();
    if !what.trim().is_empty() {
        out.push_str("## What\n");
        out.push_str(what.trim());
        out.push_str("\n\n");
    }
    let changes: Vec<String> = facts
        .workers
        .iter()
        .filter(|worker| !worker.summary.trim().is_empty())
        .map(|worker| format!("- {}: {}", worker.name, clip(&worker.summary, CHANGE_MAX)))
        .collect();
    if !changes.is_empty() {
        out.push_str("## Changes\n");
        out.push_str(&changes.join("\n"));
        out.push_str("\n\n");
    }
    out.push_str(&made_with(facts.workers.len(), facts.elapsed));
    out
}

/// `Made with dove · 3 agents · 31 s`.
pub fn made_with(workers: usize, elapsed: Option<Duration>) -> String {
    let agents = workers.max(1);
    let mut line = format!("Made with dove \u{b7} {agents} {}", if agents == 1 { "agent" } else { "agents" });
    if let Some(elapsed) = elapsed {
        line.push_str(" \u{b7} ");
        line.push_str(&span_words(elapsed));
    }
    line
}

/// A title and description from a branch's own commits, for a PR opened
/// without a Flock run: the latest subject, and the subjects as a list.
pub fn from_commits(subjects: &[String]) -> (String, String) {
    let title = subjects.first().map(|subject| clip(subject, TITLE_MAX)).unwrap_or_default();
    let body = if subjects.len() > 1 {
        format!("## Changes\n{}", subjects.iter().rev().map(|subject| format!("- {subject}")).collect::<Vec<_>>().join("\n"))
    } else {
        String::new()
    };
    (title, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// The corner-shop run of `design/app/pr-3-flock.png`, as its session
    /// recorded it.
    fn recorded() -> RunFacts {
        RunFacts {
            title: Some("Discount codes at checkout".into()),
            prompt: "Add discount codes at checkout: SAVE20, HALF and FREE.".into(),
            answer: "## Done\n\nShoppers can enter a discount code at checkout. Codes live in `server/discount.js`; no code takes more than half off.\n\n- Server, Web and Tests all finished.".into(),
            workers: vec![
                WorkerFact { name: "Server".into(), summary: "`POST /api/apply-code`, validation and rounding in cents".into() },
                WorkerFact { name: "Web".into(), summary: "code field and the updated total on the checkout page".into() },
                WorkerFact { name: "Tests".into(), summary: "4 new tests, all passing".into() },
            ],
            elapsed: Some(Duration::from_secs(31)),
        }
    }

    /// What a session recorded of the run: the prompt, the workers and
    /// their results (wrapped as the bus delivers them), the last answer.
    #[test]
    fn facts_are_read_off_the_session() {
        use crate::agents::tests::{apply, session};
        use dove_agents::{Event, Status, Subagent, Usage};
        let worker = |name: &str, task: &str| Subagent {
            id: name.into(),
            name: name.into(),
            task: task.into(),
            status: Status::Done,
            usage: Usage::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: Some("worker".into()),
            node: None,
            isolated: false,
            ran_ms: None,
        };
        let result = |from: &str, body: &str| Event::AgentMessage {
            id: format!("m-{from}").into(),
            from: from.into(),
            to: "lead".into(),
            body: body.into(),
            at: 0,
            kind: MessageKind::Result,
            reply_to: None,
        };
        let mut session = session();
        apply(
            &mut session,
            vec![
                Event::ItemAdded(Item::User { id: "u1".into(), text: "Add discount codes at checkout".into(), attachments: Vec::new() }),
                Event::Title("Discount codes at checkout".into()),
                Event::Subagents(vec![
                    worker("Server", "[Server] Apply codes on the server.\nKeep cents."),
                    worker("Web", "[Web] Add the code field."),
                ]),
                result(
                    "Server",
                    "<agent-report from=\"r1\" agent=\"Server\"><output>`POST /api/apply-code`, validation and rounding in cents</output></agent-report>",
                ),
                Event::ItemAdded(Item::Assistant {
                    id: "a1".into(),
                    text: "Shoppers can enter a discount code at checkout.\n\n- Server and Web are done.".into(),
                }),
            ],
        );
        let facts = RunFacts::of(&session);
        assert_eq!(facts.title.as_deref(), Some("Discount codes at checkout"));
        assert_eq!(facts.prompt, "Add discount codes at checkout");
        assert_eq!(
            facts.workers,
            [
                WorkerFact { name: "Server".into(), summary: "`POST /api/apply-code`, validation and rounding in cents".into() },
                // No result yet: its task's first line.
                WorkerFact { name: "Web".into(), summary: "[Web] Add the code field.".into() },
            ]
        );
        assert!(description(&facts).starts_with("## What\nShoppers can enter a discount code at checkout.\n\n## Changes\n- Server: `POST"));
    }

    #[test]
    fn a_recorded_run_reads_as_the_design() {
        let facts = recorded();
        assert_eq!(title(&facts), "Discount codes at checkout");
        assert_eq!(
            description(&facts),
            "## What\nShoppers can enter a discount code at checkout. Codes live in `server/discount.js`; no code takes more than half off.\n\n\
             ## Changes\n\
             - Server: `POST /api/apply-code`, validation and rounding in cents\n\
             - Web: code field and the updated total on the checkout page\n\
             - Tests: 4 new tests, all passing\n\n\
             Made with dove \u{b7} 3 agents \u{b7} 31 s"
        );
    }

    #[test]
    fn without_an_answer_or_workers_the_prompt_says_what() {
        let facts = RunFacts { prompt: "Fix the off-by-one in the pager.\nIt skips the last page.".into(), ..RunFacts::default() };
        assert_eq!(title(&facts), "Fix the off-by-one in the pager");
        assert_eq!(
            description(&facts),
            "## What\nFix the off-by-one in the pager.\nIt skips the last page.\n\nMade with dove \u{b7} 1 agent"
        );
    }

    /// An answer that only leads into a list ("Done:" and its points)
    /// says what through the list, a lead of more than a word kept.
    #[test]
    fn a_list_after_a_lead_in_says_what() {
        let done = RunFacts {
            answer: "Done:\n- Dragging a tab shows five drop zones.\n- Esc cancels a drag.\n\nAsk if you want more.".into(),
            ..RunFacts::default()
        };
        assert!(
            description(&done).starts_with("## What\n- Dragging a tab shows five drop zones.\n- Esc cancels a drag.\n\nMade with"),
            "{}",
            description(&done)
        );
        let lead = RunFacts { answer: "Two things changed:\n\n* The tree sorts lazily.\n".into(), ..RunFacts::default() };
        assert!(description(&lead).starts_with("## What\nTwo things changed:\n- The tree sorts lazily.\n\n"), "{}", description(&lead));
        let plain = RunFacts { answer: "Works now: the pager stops at the last page.".into(), ..RunFacts::default() };
        assert!(description(&plain).starts_with("## What\nWorks now: the pager stops at the last page.\n\n"));
    }

    #[test]
    fn long_lines_are_cut_at_a_word() {
        let long = "word ".repeat(40);
        let facts = RunFacts { prompt: long.clone(), ..RunFacts::default() };
        let cut = title(&facts);
        assert!(cut.chars().count() <= TITLE_MAX + 1, "{cut}");
        assert!(cut.ends_with("word\u{2026}"), "{cut}");
    }

    #[test]
    fn spans_read_as_words() {
        assert_eq!(span_words(Duration::from_millis(400)), "1 s");
        assert_eq!(span_words(Duration::from_secs(31)), "31 s");
        assert_eq!(span_words(Duration::from_secs(240)), "4 min");
        assert_eq!(span_words(Duration::from_secs(250)), "4 min 10 s");
        assert_eq!(span_words(Duration::from_secs(3900)), "1 h 5 min");
        assert_eq!(span_words(Duration::from_secs(7200)), "2 h");
    }

    #[test]
    fn commits_give_a_title_and_a_list() {
        let subjects = vec!["Cap codes at half off".to_string(), "Add discount codes".to_string()];
        assert_eq!(
            from_commits(&subjects),
            ("Cap codes at half off".into(), "## Changes\n- Add discount codes\n- Cap codes at half off".into())
        );
        assert_eq!(from_commits(&subjects[..1]), ("Cap codes at half off".into(), String::new()));
    }
}
