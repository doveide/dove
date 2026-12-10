//! The board's rules, apart from drawing: how a request reads on a card,
//! which day a finished task finished on, the tests a task ran, what
//! failed, and where the arrow keys go.

use std::time::Duration;

use chrono::NaiveDate;
use dove_agent::session::compaction::NOTES_TOKENS;
use dove_llm::FailureKind;

use crate::tasks::RequestParts;

/// A request on a card: "Reviewer wants to run" over the command, or
/// "Worker wants to delete 3 old files in crates/dove/src/settings_v1/".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub line: String,
    /// The command it wants to run, shown in mono under the line.
    pub command: Option<String>,
}

/// How a request read into `parts` reads, said by `who` ("Reviewer"). A
/// question the agent asks reads as it is.
pub fn ask(who: &str, parts: &RequestParts) -> Ask {
    let line = match (&parts.command, &parts.subject) {
        (None, Some(subject)) if parts.verb == "asks" => subject.clone(),
        (None, Some(subject)) => format!("{who} {} {subject}", parts.verb),
        _ => format!("{who} {}", parts.verb),
    };
    Ask { line, command: parts.command.clone() }
}

/// The line a failed run left to show under "Worker stopped: …": the
/// first `error` line of the latest failed output (oldest first), else its
/// last line.
pub fn failed_output<'a>(outputs: impl DoubleEndedIterator<Item = &'a str>) -> Option<String> {
    let output = outputs.rev().find(|output| !output.trim().is_empty())?;
    let lines = || output.lines().map(str::trim).filter(|line| !line.is_empty());
    lines().find(|line| line.starts_with("error") || line.starts_with("Error")).or_else(|| lines().next_back()).map(str::to_string)
}

/// The files a request names, from its call's arguments (`detail`, as
/// JSON): `path`, `paths`, `files` (paths, or objects with a `path`) and
/// `from`/`to`. The card offers "See files" when there are any.
pub fn request_files(detail: Option<&str>) -> Vec<String> {
    let Some(json) = detail.and_then(|detail| serde_json::from_str::<serde_json::Value>(detail).ok()) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    let mut push = |value: &serde_json::Value| match value {
        serde_json::Value::String(path) => files.push(path.clone()),
        serde_json::Value::Object(object) => {
            if let Some(path) = object.get("path").and_then(serde_json::Value::as_str) {
                files.push(path.to_string());
            }
        }
        _ => {}
    };
    for key in ["path", "from", "to"] {
        if let Some(value) = json.get(key) {
            push(value);
        }
    }
    for key in ["paths", "files"] {
        if let Some(serde_json::Value::Array(values)) = json.get(key) {
            values.iter().for_each(&mut push);
        }
    }
    files.dedup();
    files
}

/// The latest test run in a task's tool output (oldest first): tests that
/// passed and failed, summed over its `test result:` lines.
pub fn tests_result<'a>(outputs: impl DoubleEndedIterator<Item = &'a str>) -> Option<(usize, usize)> {
    outputs.rev().find_map(|output| {
        // Every card asks on each draw: an output without a run is passed
        // over without splitting it into lines.
        if !output.contains("test result: ") {
            return None;
        }
        let mut found = None;
        for line in output.lines() {
            let Some(rest) = line.trim().strip_prefix("test result: ") else { continue };
            let (passed, failed) = found.unwrap_or((0, 0));
            found = Some((passed + count_before(rest, " passed"), failed + count_before(rest, " failed")));
        }
        found
    })
}

/// The number just before `word` in `text` ("ok. 34 passed;" → 34).
fn count_before(text: &str, word: &str) -> usize {
    text.find(word)
        .and_then(|end| text[..end].rsplit(|c: char| !c.is_ascii_digit()).next())
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0)
}

/// "1 file", "9 files".
pub fn files_label(files: usize) -> String {
    if files == 1 { "1 file".into() } else { format!("{files} files") }
}

/// A file's size as See files lists it: "812 B", "4.1 KB", "2.3 MB".
pub fn size_label(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

/// Source files under `dir` (the project's `root`), as root-relative paths
/// with `/`, and when each last changed; hidden folders, build output and
/// dependencies skipped, four folders deep at most.
pub fn source_files(root: &std::path::Path, dir: &std::path::Path, depth: usize, out: &mut Vec<(String, std::time::SystemTime)>) {
    const SOURCE: [&str; 14] = ["rs", "ts", "tsx", "js", "jsx", "py", "go", "c", "cc", "cpp", "h", "hpp", "zig", "swift"];
    const SKIP: [&str; 6] = ["target", "node_modules", "dist", "build", "vendor", "out"];
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_dir() {
            if depth < 4 && !name.starts_with('.') && !SKIP.contains(&name.as_str()) {
                source_files(root, &path, depth + 1, out);
            }
        } else if path.extension().is_some_and(|ext| SOURCE.contains(&ext.to_string_lossy().as_ref()))
            && let Ok(modified) = entry.metadata().and_then(|meta| meta.modified())
            && let Ok(relative) = path.strip_prefix(root)
        {
            out.push((relative.to_string_lossy().replace('\\', "/"), modified));
        }
    }
}

/// Tasks a project with none could start from: tests for the file changed
/// last, how the project is built, and a README when it has none (else an
/// explanation of the next newest file).
pub fn ideas(project: &str, newest: &[String], readme: bool) -> Vec<String> {
    let mut ideas = Vec::new();
    if let Some(file) = newest.first() {
        ideas.push(format!("Add tests for {file}"));
    }
    ideas.push(format!("Explain how {project} is built"));
    if !readme {
        ideas.push("Write a README".into());
    } else if let Some(file) = newest.get(1) {
        let name = file.rsplit('/').next().unwrap_or(file);
        ideas.push(format!("Explain {name}"));
    }
    ideas
}

/// The day a done task finished on, as the history groups them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Day {
    Today,
    Yesterday,
    ThisWeek,
    Earlier,
}

impl Day {
    pub fn of(finished: NaiveDate, today: NaiveDate) -> Self {
        match (today - finished).num_days() {
            ..=0 => Day::Today,
            1 => Day::Yesterday,
            2..=6 => Day::ThisWeek,
            _ => Day::Earlier,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Day::Today => "Today",
            Day::Yesterday => "Yesterday",
            Day::ThisWeek => "Earlier this week",
            Day::Earlier => "Earlier",
        }
    }
}

/// A done card's age: hours today ("2h"), "yesterday" where days aren't
/// grouped (a search), else nothing (its day heads the group).
pub fn done_age(elapsed: Duration, day: Day, grouped: bool) -> String {
    match day {
        Day::Today => crate::tasks::age(elapsed, true),
        Day::Yesterday if !grouped => "yesterday".into(),
        _ => String::new(),
    }
}

/// An arrow key on the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// Where the arrow `dir` goes from card `at` (column, row) on a board
/// whose columns hold `lens` cards: up and down within the column, left
/// and right to the nearest column with cards, at the same row or its
/// last. With no card chosen yet, the first card.
pub fn step(lens: &[usize], at: Option<(usize, usize)>, dir: Dir) -> Option<(usize, usize)> {
    let Some((column, row)) = at.filter(|(column, row)| lens.get(*column).is_some_and(|len| row < len)) else {
        return lens.iter().position(|len| *len > 0).map(|column| (column, 0));
    };
    match dir {
        Dir::Up => Some((column, row.saturating_sub(1))),
        Dir::Down => Some((column, (row + 1).min(lens[column] - 1))),
        Dir::Left => (0..column).rev().find(|ix| lens[*ix] > 0).map(|ix| (ix, row.min(lens[ix] - 1))).or(Some((column, row))),
        Dir::Right => (column + 1..lens.len()).find(|ix| lens[*ix] > 0).map(|ix| (ix, row.min(lens[ix] - 1))).or(Some((column, row))),
    }
}

/// Where the arrow `dir` goes from card `at` in a grid of `len` cards,
/// `across` to a row (a narrow window's one column): left and right within
/// the row, up and down a row; at an edge it stays. With no card chosen
/// yet, the first card.
pub fn grid_step(len: usize, across: usize, at: Option<usize>, dir: Dir) -> Option<usize> {
    if len == 0 || across == 0 {
        return None;
    }
    let Some(at) = at.filter(|at| *at < len) else { return Some(0) };
    Some(match dir {
        Dir::Left if at % across > 0 => at - 1,
        Dir::Right if at % across + 1 < across && at + 1 < len => at + 1,
        Dir::Up if at >= across => at - across,
        Dir::Down if at + across < len => at + across,
        _ => at,
    })
}

/// How full the context is before it is worth compacting: the card warns
/// "Context almost full" and its ring turns yellow.
pub fn almost_full() -> f32 {
    crate::ai::context_warning()
}

/// "94%".
pub fn percent(used: f32) -> String {
    format!("{}%", (used.clamp(0., 1.) * 100.).round() as u32)
}

/// How long a retrying agent waits, from its notice "… Retrying in 8.0 s
/// (attempt 2 of 5)." ("8.0 s"); `None` for any other notice.
pub fn retrying(notice: &str) -> Option<&str> {
    let (_, after) = notice.rsplit_once("Retrying in ")?;
    let wait = after.split(" (").next().unwrap_or(after).trim_end_matches('.').trim();
    (!wait.is_empty()).then_some(wait)
}

/// Whether a retrying agent's notice is about a usage limit (the plan's or
/// the account's quota, which the provider reports as a 429 saying so)
/// rather than a request that failed on its way.
pub fn usage_limit(notice: &str) -> bool {
    let text = notice.to_ascii_lowercase();
    ["usage limit", "usage_limit", "insufficient_quota", "exceeded your current quota", "credit balance", "limit reached"]
        .iter()
        .any(|words| text.contains(words))
}

/// Why a task's agents wait, as its card says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stall {
    /// A request failed and goes again by itself: what it ran into (no
    /// connection, a timeout, a rate limit, an answer that broke off).
    Retrying(FailureKind),
    /// The provider says a usage limit is reached.
    Limit,
    /// This month's spend reached the budget set in Settings
    /// ([`crate::tasks::budget`] holds the task).
    Budget,
    /// You paused it (Pause all): its agents wait for your Resume
    /// ([`crate::tasks::pause`]).
    Paused,
}

impl Stall {
    /// From an agent's latest notice; `None` unless it is retrying.
    pub fn of(notice: &str) -> Option<Self> {
        retrying(notice)?;
        Some(if usage_limit(notice) { Self::Limit } else { Self::Retrying(dove_llm::failure_kind(notice)) })
    }

    /// "waiting for connection", "timed out after 300 s", "answer broke
    /// off", "rate limited", "limit reached", "budget reached", "by you".
    pub fn reason(self) -> String {
        match self {
            Self::Retrying(FailureKind::Connect) => "waiting for connection".into(),
            Self::Retrying(kind) => kind.to_string(),
            Self::Limit => "limit reached".into(),
            Self::Budget => "budget reached".into(),
            Self::Paused => "by you".into(),
        }
    }
}

/// An amount in US dollars as the banner says it: whole dollars bare
/// ("$50"), else with cents ("$12.40").
pub fn dollars(usd: f64) -> String {
    let cents = (usd * 100.).round();
    if cents % 100. == 0. { format!("${}", cents / 100.) } else { format!("${:.2}", cents / 100.) }
}

/// The wait of a retry notice ("963ms", "6.2s", "8.0 s") as the banner
/// says it: whole seconds rounded up ("8 s"), minutes past one ("5 min").
/// Anything else is shown as it came.
pub fn wait_label(wait: &str) -> String {
    let text = wait.trim();
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let Ok(value) = number.parse::<f64>() else { return text.to_string() };
    let secs = match unit.trim() {
        "ms" => value / 1000.,
        "s" | "" => value,
        "m" | "min" => value * 60.,
        _ => return text.to_string(),
    };
    let secs = secs.ceil().max(1.) as u64;
    if secs < 60 { format!("{secs} s") } else { format!("{} min", secs.div_ceil(60)) }
}

/// The period a usage limit covers, as the provider's message names it:
/// "this month's", "this week's", "today's", else "your usage".
pub fn limit_period(notice: &str) -> &'static str {
    let text = notice.to_ascii_lowercase();
    if text.contains("month") {
        "this month's"
    } else if text.contains("week") {
        "this week's"
    } else if text.contains("daily") || text.contains("today") {
        "today's"
    } else {
        "your usage"
    }
}

/// When a usage limit lifts, when the provider's message says it ("…
/// resets in 6 days."): "6 days".
pub fn resets_in(notice: &str) -> Option<&str> {
    let at = notice.to_ascii_lowercase().find("resets in ")? + "resets in ".len();
    let rest = notice.get(at..)?;
    let end = rest.find(['.', ',', ';', '(', ')']).unwrap_or(rest.len());
    Some(rest[..end].trim()).filter(|when| !when.is_empty())
}

/// Whether models of `provider` run on this machine.
pub fn is_local_provider(provider: &str) -> bool {
    matches!(provider.to_ascii_lowercase().as_str(), "ollama" | "lmstudio" | "lm-studio" | "llamacpp" | "llama.cpp" | "local")
}

/// Whether model ids `a` and `b` name the same model, either one with its
/// provider in front ("fake/claude-opus-5-5", "claude-opus-5-5").
pub fn same_model(a: &str, b: &str) -> bool {
    !a.is_empty() && a.rsplit('/').next() == b.rsplit('/').next()
}

/// What a usage limit on `current` offers to switch to: another model of
/// the same provider (not a local one), and a local model.
pub fn limit_choices<'a>(
    models: &'a [dove_agents::ModelInfo],
    current: &str,
) -> (Option<&'a dove_agents::ModelInfo>, Option<&'a dove_agents::ModelInfo>) {
    let local = |info: &&dove_agents::ModelInfo| info.provider.as_deref().is_some_and(is_local_provider);
    let provider = models.iter().find(|info| same_model(&info.id, current)).map(|info| &info.provider);
    let sibling = models
        .iter()
        .find(|info| !same_model(&info.id, current) && provider.is_some_and(|provider| info.provider == *provider) && !local(info));
    (sibling, models.iter().find(local))
}

/// Where to raise the limit with the provider of `model`, when it has a
/// page for it.
pub fn billing_page(model: &str) -> Option<&'static str> {
    match provider_of(model) {
        "anthropic" => Some("https://console.anthropic.com/settings/billing"),
        "openai" => Some("https://platform.openai.com/settings/organization/billing"),
        "openrouter" => Some("https://openrouter.ai/settings/credits"),
        _ => None,
    }
}

/// The company behind `model` (`anthropic/claude-opus-5-5`), as the banner
/// names it.
pub fn provider_name(model: &str) -> &'static str {
    match provider_of(model) {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        "google" => "Google",
        "openrouter" => "OpenRouter",
        "ollama" => "Ollama",
        _ => "the AI provider",
    }
}

/// The provider's status page, when it has one.
pub fn status_page(model: &str) -> Option<&'static str> {
    match provider_of(model) {
        "anthropic" => Some("https://status.anthropic.com"),
        "openai" => Some("https://status.openai.com"),
        "google" => Some("https://status.cloud.google.com"),
        "openrouter" => Some("https://status.openrouter.ai"),
        _ => None,
    }
}

fn provider_of(model: &str) -> &'static str {
    let (provider, id) = model.split_once('/').unwrap_or(("", model));
    let provider = provider.split('-').next().unwrap_or(provider);
    match provider {
        "anthropic" => "anthropic",
        "openai" => "openai",
        "google" => "google",
        "openrouter" => "openrouter",
        "ollama" => "ollama",
        _ if id.starts_with("claude") => "anthropic",
        _ if id.starts_with("gpt") => "openai",
        _ if id.starts_with("gemini") => "google",
        _ => "",
    }
}

/// A model as people say it: `anthropic/claude-sonnet-5` → "Sonnet 5",
/// `claude-opus-5-5` → "Opus 5.5", `gpt-5.1-codex` → "GPT 5.1 codex".
pub fn model_label(model: &str) -> String {
    let id = model.rsplit('/').next().unwrap_or(model);
    let id = id.strip_prefix("claude-").unwrap_or(id);
    let mut words: Vec<String> = Vec::new();
    for part in id.split('-').filter(|part| !part.is_empty()) {
        let number = part.chars().all(|c| c.is_ascii_digit() || c == '.');
        // "5" then "5": a version, "5.5".
        let version = number && words.last().is_some_and(|last| last.chars().all(|c| c.is_ascii_digit()));
        if version {
            if let Some(last) = words.last_mut() {
                last.push('.');
                last.push_str(part);
            }
        } else if words.is_empty() && part.eq_ignore_ascii_case("gpt") {
            words.push("GPT".into());
        } else if words.is_empty() {
            let mut chars = part.chars();
            words.push(chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default());
        } else {
            words.push(part.to_string());
        }
    }
    words.join(" ")
}

/// About how full the context is after compacting: the system prompt and
/// tools, the newest part kept verbatim (`keep` tokens) and the notes (the
/// size the runtime reckons with), out of `window`; never more than now.
pub fn after_compacting(system: u64, keep: u64, window: u64, now: f32) -> f32 {
    if window == 0 {
        return now;
    }
    ((system + keep + NOTES_TOKENS) as f32 / window as f32).min(now)
}

/// How far a compaction's notes are, 0..=1: the tokens written of the
/// `expected` size notes come to. Notes can run longer than usual, so the
/// bar stops short of full until they are done.
pub fn notes_done(written: u64, expected: u64) -> f32 {
    if expected == 0 {
        return 0.;
    }
    (written as f32 / expected as f32).min(0.95)
}

/// About how long the notes take yet, at the rate they streamed since
/// `since` (how long ago they began, and how much was written then).
/// `None` until a second of writing gives a rate to go by.
pub fn notes_left(written: u64, expected: u64, since: Option<(Duration, u64)>) -> Option<Duration> {
    let (elapsed, then) = since?;
    let streamed = written.saturating_sub(then);
    if elapsed < Duration::from_secs(1) || streamed == 0 {
        return None;
    }
    let rate = streamed as f64 / elapsed.as_secs_f64();
    Some(Duration::from_secs_f64(expected.saturating_sub(written) as f64 / rate))
}

/// "about 10 s", "about 2 min"; under five seconds, "almost done".
pub fn about(left: Duration) -> String {
    let secs = left.as_secs();
    match secs {
        0..5 => "almost done".into(),
        5..60 => format!("about {} s", (secs + 2) / 5 * 5),
        _ => format!("about {} min", secs.div_ceil(60)),
    }
}

/// What a task started from another carries in: the original's title and
/// brief, and a summary of it (its plan, the files it changed, its notes
/// from a compaction and its last report).
pub struct Carried<'a> {
    /// A branch goes on beside the original; a follow-up comes after it.
    pub branch: bool,
    pub title: &'a str,
    pub brief: Option<&'a str>,
    /// Its plan's steps and whether each is done.
    pub plan: Vec<(&'a str, bool)>,
    /// Files it changed, with lines added and removed when known (a task
    /// read back from its saved chat names its files only).
    pub files: Vec<(String, Option<(usize, usize)>)>,
    pub notes: Option<&'a str>,
    pub report: Option<&'a str>,
}

/// The most of a summary's notes or report a new task carries: enough to go
/// on from, short of crowding its own context.
const CARRIED_CHARS: usize = 6_000;

/// The text the new task's prompt starts with.
pub fn carried_context(carried: &Carried) -> String {
    let title = carried.title;
    let mut text = if carried.branch {
        format!("This task branches off the task “{title}”, which carries on separately: don't redo or undo its work.\n")
    } else {
        format!("This task follows up on the finished task “{title}”.\n")
    };
    if let Some(brief) = carried.brief.map(str::trim).filter(|brief| !brief.is_empty()) {
        text.push_str("\nIts brief:\n");
        for line in brief.lines() {
            text.push_str(&format!("> {line}\n"));
        }
    }
    if !carried.plan.is_empty() {
        text.push_str("\nIts plan:\n");
        for (step, done) in &carried.plan {
            text.push_str(&format!("- [{}] {step}\n", if *done { "x" } else { " " }));
        }
    }
    if !carried.files.is_empty() {
        text.push_str("\nFiles it changed:\n");
        for (path, counts) in &carried.files {
            match counts {
                Some((added, removed)) => text.push_str(&format!("- {path} (+{added} −{removed})\n")),
                None => text.push_str(&format!("- {path}\n")),
            }
        }
    }
    for (heading, body) in [("Its notes so far", carried.notes), ("Its last report", carried.report)] {
        if let Some(body) = body.map(str::trim).filter(|body| !body.is_empty()) {
            text.push_str(&format!("\n{heading}:\n{}\n", clip(body, CARRIED_CHARS)));
        }
    }
    text.push_str("\nThe new task:");
    text
}

/// The first line of `text`, trimmed and cut to `max` characters with
/// "…": a worker's row on a card says what it does in one line.
pub fn summary(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    match line.char_indices().nth(max) {
        Some(_) => format!("{}…", line.chars().take(max.saturating_sub(1)).collect::<String>().trim_end()),
        None => line.to_string(),
    }
}

/// `text` cut to its last `max` characters (the newest part), marked.
fn clip(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - max).collect();
    format!("…{tail}")
}

/// What a saved task came to, from its calls (name, arguments, whether it
/// ran without error): the files its edits named (relative to the task's
/// folder as given) and the agents it started, by name and kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CameTo {
    pub files: std::collections::BTreeSet<String>,
    pub agents: Vec<(String, String)>,
    /// The latest plan it set (`plan` with `set`): steps, each done or not.
    pub plan: Vec<(String, bool)>,
}

impl CameTo {
    pub fn call(&mut self, name: &str, args: &serde_json::Value, ok: bool) {
        if name == "task" {
            for task in args.get("tasks").and_then(serde_json::Value::as_array).into_iter().flatten() {
                let field = |key: &str| task.get(key).and_then(serde_json::Value::as_str).map(str::to_string);
                let kind = field("agent").unwrap_or_else(|| "worker".into());
                self.agents.push((field("name").unwrap_or_else(|| kind.clone()), kind));
            }
            return;
        }
        if name == "plan"
            && let Some(set) = args.get("set").and_then(serde_json::Value::as_array)
        {
            self.plan = set
                .iter()
                .filter_map(|step| {
                    let text = step.get("text")?.as_str()?.to_string();
                    Some((text, step.get("status").and_then(serde_json::Value::as_str) == Some("done")))
                })
                .collect();
            return;
        }
        if !ok
            || !matches!(
                dove_agents::tool_kind(name, args),
                dove_agents::ToolKind::Edit | dove_agents::ToolKind::Delete | dove_agents::ToolKind::Move
            )
        {
            return;
        }
        let entries: Vec<&serde_json::Value> = match args.get("files").and_then(serde_json::Value::as_array) {
            Some(files) => files.iter().collect(),
            None => vec![args],
        };
        for entry in entries {
            if let Some(path) = entry.get("path").and_then(serde_json::Value::as_str) {
                self.files.insert(path.replace('\\', "/").trim_start_matches("./").to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::NaiveDate;

    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn arrows_walk_a_two_wide_grid_and_stop_at_its_edges() {
        // Five cards: rows [0 1] [2 3] [4].
        assert_eq!(grid_step(5, 2, None, Dir::Down), Some(0), "the first card first");
        assert_eq!(grid_step(5, 2, Some(0), Dir::Right), Some(1));
        assert_eq!(grid_step(5, 2, Some(1), Dir::Right), Some(1), "the row's end");
        assert_eq!(grid_step(5, 2, Some(1), Dir::Down), Some(3));
        assert_eq!(grid_step(5, 2, Some(3), Dir::Down), Some(3), "no card under it");
        assert_eq!(grid_step(5, 2, Some(2), Dir::Down), Some(4));
        assert_eq!(grid_step(5, 2, Some(4), Dir::Right), Some(4), "the last card has no neighbour");
        assert_eq!(grid_step(5, 2, Some(4), Dir::Up), Some(2));
        assert_eq!(grid_step(5, 2, Some(2), Dir::Left), Some(2), "the row's start");
        assert_eq!(grid_step(0, 2, None, Dir::Down), None, "nothing to choose");
        assert_eq!(grid_step(3, 2, Some(9), Dir::Up), Some(0), "a card gone: back to the first");
    }

    #[test]
    fn a_retry_notice_says_how_long_it_waits() {
        assert_eq!(retrying("overloaded_error: Overloaded. Retrying in 8.0 s (attempt 2 of 5)."), Some("8.0 s"));
        assert_eq!(retrying("Edited 3 files"), None);
    }

    #[test]
    fn models_read_like_their_names() {
        assert_eq!(model_label("anthropic/claude-sonnet-5"), "Sonnet 5");
        assert_eq!(model_label("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_label("openai/gpt-5.1-codex"), "GPT 5.1 codex");
        assert_eq!(provider_name("claude-opus-5-5"), "Anthropic");
        assert_eq!(provider_name("anthropic-api/claude-opus-5-5"), "Anthropic");
        assert_eq!(status_page("local/qwen"), None);
    }

    #[test]
    fn compacting_frees_all_but_the_kept_part() {
        let after = after_compacting(20_000, 16_000, 200_000, 0.94);
        assert!((after - 0.2).abs() < 0.001, "{after}");
        assert_eq!(after_compacting(20_000, 16_000, 200_000, 0.1), 0.1);
    }

    #[test]
    fn compacting_shows_how_far_its_notes_are_and_the_time_left() {
        assert_eq!(notes_done(1_000, 4_000), 0.25);
        // Longer notes than usual never fill the bar before they are done.
        assert_eq!(notes_done(6_000, 4_000), 0.95);
        assert_eq!(notes_done(10, 0), 0.);
        // 2 000 tokens in 10 s since the first 400: 200 a second, 1 600
        // tokens to go.
        assert_eq!(notes_left(2_400, 4_000, Some((Duration::from_secs(10), 400))), Some(Duration::from_secs(8)));
        assert_eq!(notes_left(2_400, 4_000, Some((Duration::from_millis(500), 400))), None);
        assert_eq!(notes_left(400, 4_000, Some((Duration::from_secs(3), 400))), None);
        assert_eq!(notes_left(400, 4_000, None), None);
        assert_eq!(notes_left(5_000, 4_000, Some((Duration::from_secs(10), 400))), Some(Duration::ZERO));
        assert_eq!(about(Duration::from_secs(9)), "about 10 s");
        assert_eq!(about(Duration::from_secs(2)), "almost done");
        assert_eq!(about(Duration::from_secs(95)), "about 2 min");
    }

    #[test]
    fn a_usage_limit_is_told_from_the_network_being_down() {
        assert!(usage_limit("HTTP 429: usage_limit_reached: The usage limit has been reached. Retrying in 60.0 s (attempt 1 of 5)."));
        assert!(usage_limit("HTTP 429: insufficient_quota: You exceeded your current quota. Retrying in 8.0 s (attempt 2 of 5)."));
        assert!(!usage_limit("HTTP 429 (retry after 2.5s): rate_limit_error: Slow down. Retrying in 8.0 s (attempt 2 of 5)."));
        assert!(!usage_limit("network error: connection refused. Retrying in 8.0 s (attempt 2 of 5)."));
        assert_eq!(billing_page("anthropic/claude-opus-5-5"), Some("https://console.anthropic.com/settings/billing"));
    }

    #[test]
    fn a_usage_limit_offers_another_model_of_the_provider_and_a_local_one() {
        let model = |id: &str, name: &str, provider: &str| dove_agents::ModelInfo {
            id: id.into(),
            name: name.into(),
            provider: Some(provider.into()),
        };
        let models = [
            model("fake/claude-opus-5-5", "Opus 5.5", "fake"),
            model("other/gpt-6", "GPT 6", "other"),
            model("fake/claude-sonnet-5", "Sonnet 5", "fake"),
            model("ollama/qwen3-coder", "Qwen3 Coder", "ollama"),
        ];
        let (sibling, local) = limit_choices(&models, "claude-opus-5-5");
        assert_eq!(sibling.map(|info| &*info.name), Some("Sonnet 5"));
        assert_eq!(local.map(|info| &*info.name), Some("Qwen3 Coder"));
        // A model the list doesn't have has no siblings.
        assert_eq!(limit_choices(&models, "gemini-3").0, None);
        assert!(same_model("fake/claude-opus-5-5", "claude-opus-5-5"));
        assert!(!same_model("", ""));
    }

    #[test]
    fn a_retry_reads_as_its_cause_its_wait_and_when_a_limit_lifts() {
        let limit =
            "HTTP 429: usage_limit_reached: You reached your monthly usage limit. It resets in 6 days. Retrying in 5m (attempt 1 of 5).";
        assert_eq!(Stall::of(limit), Some(Stall::Limit));
        let offline = Stall::of("network error: io: Connection refused (os error 61). Retrying in 963ms (attempt 1 of 5).");
        assert_eq!(offline, Some(Stall::Retrying(FailureKind::Connect)));
        assert_eq!(offline.map(Stall::reason).as_deref(), Some("waiting for connection"));
        // A long answer the provider broke off is no lost connection (#291).
        let cut = Stall::of(
            "OpenAI-compatible stream error: server_error: stream failed: the response ended before it completed; retry the request. Retrying in 437ms (attempt 1 of 10).",
        );
        assert_eq!(cut, Some(Stall::Retrying(FailureKind::Cut)));
        assert_eq!(cut.map(Stall::reason).as_deref(), Some("answer broke off"));
        let slow = Stall::of("HTTP 429 (retry after 2.5s): rate_limit_error: Slow down. Retrying in 2.5 s (attempt 1 of 10).");
        assert_eq!(slow.map(Stall::reason).as_deref(), Some("rate limited"));
        assert_eq!(Stall::of("Compacted 212 messages."), None);
        assert_eq!(limit_period(limit), "this month's");
        assert_eq!(limit_period("usage_limit_reached: daily limit"), "today's");
        assert_eq!(limit_period("insufficient_quota: You exceeded your current quota"), "your usage");
        assert_eq!(resets_in(limit), Some("6 days"));
        assert_eq!(resets_in("usage limit reached"), None);
        assert_eq!(wait_label("963ms"), "1 s");
        assert_eq!(wait_label("6.2s"), "7 s");
        assert_eq!(wait_label("8.0 s"), "8 s");
        assert_eq!(wait_label("5m"), "5 min");
        assert_eq!(wait_label("soon"), "soon");
    }

    #[test]
    fn a_worker_row_summarizes_its_brief_in_one_short_line() {
        let brief = "Strengthen the search of this engine: iterative deepening, move ordering\nand a transposition table.";
        assert_eq!(summary(brief, 30), "Strengthen the search of this…");
        assert_eq!(summary(brief, 30).chars().count(), 30);
        assert_eq!(summary("\n  editing vt/parser.rs  \nmore", 30), "editing vt/parser.rs");
        assert_eq!(summary("done", 4), "done");
    }

    #[test]
    fn a_follow_up_carries_the_brief_the_plan_the_files_and_the_newest_report() {
        let report = format!("{}END", "x".repeat(CARRIED_CHARS + 10));
        let text = carried_context(&Carried {
            branch: false,
            title: "README screenshots",
            brief: Some("add screenshots\nto the README"),
            plan: vec![("take them", true), ("link them", false)],
            files: vec![("docs/screenshots.md".into(), Some((3, 1))), ("docs/old.md".into(), None)],
            notes: None,
            report: Some(&report),
        });
        assert!(text.starts_with("This task follows up on the finished task “README screenshots”."), "{text}");
        assert!(text.contains("> add screenshots\n> to the README\n"), "{text}");
        assert!(text.contains("- [x] take them\n- [ ] link them\n"), "{text}");
        assert!(text.contains("- docs/screenshots.md (+3 −1)\n- docs/old.md\n"), "{text}");
        // A long report keeps its end, where it says what came of it.
        assert!(text.contains("END\n") && !text.contains(&"x".repeat(CARRIED_CHARS + 1)), "too long");
        assert!(!text.contains("Its notes so far"));
        assert!(text.ends_with("The new task:"));
        let branch = carried_context(&Carried {
            branch: true,
            title: "t",
            brief: None,
            plan: vec![],
            files: vec![],
            notes: Some("n"),
            report: None,
        });
        assert!(branch.contains("carries on separately") && branch.contains("Its notes so far:\nn\n"), "{branch}");
    }

    #[test]
    fn a_command_request_says_who_wants_to_run_it_and_shows_the_command() {
        let parts = crate::tasks::request_parts("[Reviewer1] $ cargo test -p dove-git gutter::", None);
        let ask = ask("Reviewer", &parts);
        assert_eq!(ask.line, "Reviewer wants to run");
        assert_eq!(ask.command.as_deref(), Some("cargo test -p dove-git gutter::"));
    }

    #[test]
    fn other_requests_name_what_they_touch_and_questions_read_as_asked() {
        let parts = crate::tasks::request_parts("[Worker2] Delete crates/dove/src/settings_v1/mod.rs", None);
        assert_eq!(ask("Worker", &parts).line, "Worker wants to delete crates/dove/src/settings_v1/mod.rs");
        let parts = crate::tasks::request_parts("Which branch should I use?", None);
        assert_eq!(ask("AI", &parts).line, "Which branch should I use?");
    }

    #[test]
    fn a_failure_shows_the_error_its_run_printed() {
        let build = "   Compiling dove\nerror[E0433]: use of undeclared crate `osc8`\n --> src/vt.rs:3:5\nerror: aborting";
        assert_eq!(failed_output(["ok", build].into_iter()).as_deref(), Some("error[E0433]: use of undeclared crate `osc8`"));
        assert_eq!(failed_output(["timed out after 60 s\n"].into_iter()).as_deref(), Some("timed out after 60 s"));
        assert_eq!(failed_output([""].into_iter()), None);
    }

    #[test]
    fn the_files_of_a_request_come_from_its_arguments() {
        let detail = r#"{"paths":["a.rs","b.rs"],"files":[{"path":"c.rs","content":"x"}],"path":"d.rs"}"#;
        assert_eq!(request_files(Some(detail)), ["d.rs", "a.rs", "b.rs", "c.rs"]);
        assert!(request_files(Some("cargo test")).is_empty());
        assert!(request_files(None).is_empty());
    }

    #[test]
    fn the_latest_test_run_sums_its_crates() {
        let first = "test result: FAILED. 3 passed; 2 failed; 0 ignored";
        let latest = "running 4 tests\ntest result: ok. 30 passed; 0 failed;\n  test result: ok. 4 passed; 0 failed; 1 ignored";
        assert_eq!(tests_result([first, latest, "Compiling dove"].into_iter()), Some((34, 0)));
        assert_eq!(tests_result([first].into_iter()), Some((3, 2)));
        assert_eq!(tests_result(["no tests here"].into_iter()), None);
    }

    #[test]
    fn done_tasks_group_by_day() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
        let day = |d| NaiveDate::from_ymd_opt(2026, 12, d).unwrap();
        assert_eq!(Day::of(day(6), today), Day::Today);
        assert_eq!(Day::of(day(5), today), Day::Yesterday);
        assert_eq!(Day::of(day(1), today), Day::ThisWeek);
        assert_eq!(Day::of(NaiveDate::from_ymd_opt(2026, 11, 29).unwrap(), today), Day::Earlier);
        assert_eq!(done_age(Duration::from_secs(7300), Day::Today, true), "2h");
        assert_eq!(done_age(Duration::from_secs(90_000), Day::Yesterday, false), "yesterday");
        assert_eq!(done_age(Duration::from_secs(90_000), Day::Yesterday, true), "");
    }

    #[test]
    fn arrows_move_between_cards_and_skip_empty_columns() {
        let lens = [2, 0, 3, 1];
        assert_eq!(step(&lens, None, Dir::Down), Some((0, 0)));
        assert_eq!(step(&lens, Some((0, 1)), Dir::Down), Some((0, 1)));
        assert_eq!(step(&lens, Some((0, 1)), Dir::Right), Some((2, 1)));
        assert_eq!(step(&lens, Some((2, 2)), Dir::Right), Some((3, 0)));
        assert_eq!(step(&lens, Some((2, 2)), Dir::Left), Some((0, 1)));
        assert_eq!(step(&lens, Some((3, 0)), Dir::Right), Some((3, 0)));
        // A card that went away (its task moved): start over.
        assert_eq!(step(&lens, Some((1, 0)), Dir::Up), Some((0, 0)));
        assert_eq!(step(&[0, 0], None, Dir::Down), None);
    }

    #[test]
    fn percentages_round() {
        assert_eq!(percent(0.938), "94%");
        assert_eq!(percent(1.3), "100%");
    }

    #[test]
    fn sizes_read_in_the_largest_whole_unit() {
        assert_eq!(size_label(812), "812 B");
        assert_eq!(size_label(4198), "4.1 KB");
        assert_eq!(size_label(2_411_724), "2.3 MB");
    }

    #[test]
    fn ideas_come_from_the_project() {
        let newest = ["src/feed.ts".to_string(), "src/pages/index.ts".to_string()];
        assert_eq!(ideas("blog", &newest, false), ["Add tests for src/feed.ts", "Explain how blog is built", "Write a README"]);
        assert_eq!(ideas("blog", &newest, true)[2], "Explain index.ts");
        assert_eq!(ideas("blog", &[], true), ["Explain how blog is built"]);
    }

    #[test]
    fn a_saved_task_came_to_its_edited_files_and_started_agents() {
        let mut came = CameTo::default();
        came.call("write", &serde_json::json!({"path": "./src/a.rs", "content": ""}), true);
        came.call("edit", &serde_json::json!({"files": [{"path": "src/a.rs"}, {"path": "src\\b.rs"}]}), true);
        came.call("write", &serde_json::json!({"path": "src/failed.rs"}), false);
        came.call("read", &serde_json::json!({"path": "src/c.rs"}), true);
        came.call("task", &serde_json::json!({"tasks": [{"name": "Worker", "agent": "worker"}, {"agent": "runner"}]}), true);
        assert_eq!(came.files.into_iter().collect::<Vec<_>>(), ["src/a.rs", "src/b.rs"]);
        assert_eq!(came.agents, [("Worker".to_string(), "worker".to_string()), ("runner".into(), "runner".into())]);
    }

    /// "$50" for whole dollars; cents shown with both digits, rounded.
    #[test]
    fn dollars_as_the_banner_says_them() {
        assert_eq!(dollars(50.), "$50");
        assert_eq!(dollars(12.4), "$12.40");
        assert_eq!(dollars(0.999), "$1");
        assert_eq!(dollars(7.005_1), "$7.01");
    }
}
