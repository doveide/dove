//! Rules the user added: commands and websites agents may use without
//! asking, or never (Always allow on a request, Settings › Agents ›
//! Permission rules). The user's own live in `<agent dir>/permissions.json`:
//! all projects', and the ones they picked in dove for one project, which
//! name its folder and apply there only ([`for_project`]). A project's
//! own, committed with it, live in `<project>/.dove/permissions.json`. Each
//! file is `{"rules": [...]}`. A project's file only adds Never rules until
//! the user says yes for the project ([`super::trust`]); a one-time allow
//! counts only from the user's own file.
//!
//! What ran without asking is counted per pattern ("used 41 times") and
//! kept for a week ("What agents ran this week") in
//! `<agent dir>/permissions-used.json`.

use std::{
    collections::{BTreeMap, HashMap},
    io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{Category, command_category, command_matches, normalize, parts, program, segments, unwrapped, words};

/// What a rule is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// Command lines (`cargo test *`).
    Command,
    /// Websites by their address (`docs.rs`, `*` for any).
    Site,
}

/// What a rule does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Allow,
    Deny,
}

/// One rule: any of its patterns matches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub target: Target,
    pub effect: Effect,
    pub patterns: Vec<String>,
    /// The task it was added from with Always allow; `None`: added by the
    /// user on the rules page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// When it was added (Unix seconds; 0: unknown).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub added: u64,
    /// Allows one call, then removes itself (Allow this once after a Never
    /// rule stopped it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub once: bool,
    /// The project folder it applies in, for a rule in the user's own file
    /// they picked for one project; `None`: wherever its file applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Rule {
    pub fn new(target: Target, effect: Effect, patterns: Vec<String>, from: Option<String>) -> Self {
        let patterns = patterns.iter().map(|pattern| clean(target, pattern)).filter(|pattern| !pattern.is_empty()).collect();
        Self { target, effect, patterns, from, added: now(), once: false, project: None }
    }

    /// Whether it applies in the project at `cwd` (`None`: no project).
    pub fn applies_in(&self, cwd: Option<&Path>) -> bool {
        self.project
            .as_deref()
            .is_none_or(|folder| cwd.is_some_and(|cwd| dove_os::paths::path_key(Path::new(folder)) == dove_os::paths::path_key(cwd)))
    }

    /// Whether it matches the simple command `segment`.
    fn matches_command(&self, segment: &str) -> bool {
        let segment = normalize(segment);
        self.target == Target::Command && self.patterns.iter().any(|pattern| command_matches(&normalize(pattern), &segment))
    }

    /// Whether it matches `host`.
    fn matches_host(&self, host: &str) -> bool {
        self.target == Target::Site && self.patterns.iter().any(|pattern| site_matches(pattern, host))
    }
}

/// A pattern as rules keep it: commands' words single-spaced, sites lower
/// case without `https://` or a path.
fn clean(target: Target, pattern: &str) -> String {
    match target {
        Target::Command => normalize(pattern),
        Target::Site => {
            let pattern = pattern.trim().to_lowercase();
            if pattern == "*" {
                return pattern;
            }
            host(&pattern).unwrap_or(pattern)
        }
    }
}

/// The time now in Unix seconds.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    rules: Vec<Rule>,
}

/// All projects' rules.
pub fn user_file(agent_dir: &Path) -> PathBuf {
    agent_dir.join("permissions.json")
}

/// The rules of the project at `root`.
pub fn project_file(root: &Path) -> PathBuf {
    root.join(".dove").join("permissions.json")
}

type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    std::fs::metadata(path).ok().and_then(|meta| Some((meta.modified().ok()?, meta.len())))
}

/// A rules file as read: its rules, and why it can't be read when it is
/// there but isn't a rules file.
#[derive(Clone, Default)]
struct Read {
    rules: Arc<Vec<Rule>>,
    error: Option<String>,
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, (Stamp, Read)>>> = LazyLock::new(Mutex::default);

/// `path` as read, again when the file changes.
fn read(path: &Path) -> Read {
    let now = stamp(path);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((known, read)) = cache.get(path)
        && *known == now
    {
        return read.clone();
    }
    let read = match std::fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Read::default(),
        Err(error) => Read { rules: Arc::default(), error: Some(error.to_string()) },
        Ok(text) => match serde_json::from_str::<File>(text.trim_start_matches('\u{feff}')) {
            Ok(file) => Read { rules: Arc::new(file.rules), error: None },
            Err(error) => Read { rules: Arc::default(), error: Some(error.to_string()) },
        },
    };
    cache.insert(path.to_path_buf(), (now, read.clone()));
    read
}

/// The rules in `path`: none when it is missing or can't be read
/// ([`unreadable`]). Read again when the file changes.
pub fn load(path: &Path) -> Arc<Vec<Rule>> {
    read(path).rules
}

/// Why `path` can't be read as rules, when it is there but isn't a rules
/// file (a hand edit's typo, a merge conflict). Until it is fixed every
/// action asks ([`Added::unreadable`]) and dove doesn't write to it.
pub fn unreadable(path: &Path) -> Option<String> {
    read(path).error
}

/// Why every action asks while `path` can't be read.
pub fn unreadable_reason(path: &Path) -> String {
    format!("{} can't be read, so its rules can't be checked: every action asks until the file is fixed.", path.display())
}

/// The rules of `path` to change; an error, and nothing written, when it
/// can't be read.
fn editable(path: &Path) -> io::Result<Vec<Rule>> {
    let read = read(path);
    match read.error {
        Some(error) => Err(io::Error::other(format!(
            "{} can't be read ({error}), so it was left as it is. Fix or remove it, then try again.",
            path.display()
        ))),
        None => Ok(read.rules.as_ref().clone()),
    }
}

/// Write `rules` to `path`; none removes the file.
pub fn save(path: &Path, rules: &[Rule]) -> io::Result<()> {
    if rules.is_empty() {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    let text = serde_json::to_string_pretty(&File { rules: rules.to_vec() }).map_err(io::Error::other)?;
    dove_flow::store::write_atomic(path, (text + "\n").as_bytes())
}

/// Add `rule` to `path`. Its patterns leave the file's rules of the other
/// effect (allowing what was never allowed takes the Never away); a rule
/// already there isn't added twice.
pub fn add(path: &Path, rule: Rule) -> io::Result<()> {
    let mut rules = editable(path)?;
    for other in
        rules.iter_mut().filter(|other| other.target == rule.target && other.effect != rule.effect && other.project == rule.project)
    {
        other.patterns.retain(|pattern| !rule.patterns.contains(pattern));
    }
    rules.retain(|other| !other.patterns.is_empty());
    let known = rules.iter().any(|other| {
        other.target == rule.target
            && other.effect == rule.effect
            && other.patterns == rule.patterns
            && other.once == rule.once
            && other.project == rule.project
    });
    if !known {
        rules.push(rule);
    }
    save(path, &rules)
}

/// Where a rule the user picks in dove for the project at `root` goes, and
/// the rule as kept there: their own file in `agent_dir`, for that folder
/// only. It applies to them at once and is never shared with the project.
pub fn for_project(agent_dir: &Path, root: &Path, mut rule: Rule) -> (PathBuf, Rule) {
    rule.project = Some(root.to_string_lossy().into_owned());
    (user_file(agent_dir), rule)
}

/// Remove `rule` from `path`; false when it isn't there.
pub fn remove(path: &Path, rule: &Rule) -> io::Result<bool> {
    let mut rules = editable(path)?;
    let Some(at) = rules.iter().position(|other| other == rule) else { return Ok(false) };
    rules.remove(at);
    save(path, &rules).map(|()| true)
}

/// Put `new` where `old` is in `path` (or at the end when `old` is gone).
pub fn replace(path: &Path, old: &Rule, new: Rule) -> io::Result<()> {
    let mut rules = editable(path)?;
    match rules.iter().position(|other| other == old) {
        Some(at) => rules[at] = new,
        None => rules.push(new),
    }
    save(path, &rules)
}

/// The rules that apply in a project: its own and all projects'.
#[derive(Clone, Debug, Default)]
pub struct Added {
    /// The project's: only its Never rules while the user hasn't said yes
    /// for it ([`super::trust`]).
    pub project: Option<(PathBuf, Arc<Vec<Rule>>)>,
    /// The user's own: all projects', and the ones they picked for this
    /// project.
    pub user: Option<(PathBuf, Arc<Vec<Rule>>)>,
    /// The files of the two that can't be read ([`unreadable`]).
    pub unreadable: Vec<PathBuf>,
}

/// A rule that decided a call, and the file it is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Matched {
    pub file: PathBuf,
    pub rule: Rule,
    pub pattern: String,
}

impl Added {
    /// The rules for a call working in `cwd`, with the user's in `agent_dir`.
    pub fn load(agent_dir: Option<&Path>, cwd: Option<&Path>) -> Self {
        let read = |path: PathBuf| {
            let rules = load(&path);
            (!rules.is_empty()).then_some((path, rules))
        };
        let project = cwd.and_then(|cwd| {
            let (path, rules) = read(project_file(cwd))?;
            if super::trust::trusted(agent_dir, cwd) {
                return Some((path, rules));
            }
            let never: Vec<Rule> = rules.iter().filter(|rule| rule.effect == Effect::Deny).cloned().collect();
            (!never.is_empty()).then(|| (path, Arc::new(never)))
        });
        let unreadable =
            cwd.map(project_file).into_iter().chain(agent_dir.map(user_file)).filter(|path| unreadable(path).is_some()).collect();
        let user = agent_dir.map(user_file).and_then(read).and_then(|(path, rules)| {
            if rules.iter().all(|rule| rule.applies_in(cwd)) {
                return Some((path, rules));
            }
            let here: Vec<Rule> = rules.iter().filter(|rule| rule.applies_in(cwd)).cloned().collect();
            (!here.is_empty()).then(|| (path, Arc::new(here)))
        });
        Self { project, user, unreadable }
    }

    fn all(&self) -> impl Iterator<Item = (&PathBuf, &Rule)> {
        self.project.iter().chain(&self.user).flat_map(|(path, rules)| rules.iter().map(move |rule| (path, rule)))
    }

    fn matched(file: &Path, rule: &Rule, pattern: &str) -> Matched {
        Matched { file: file.to_path_buf(), rule: rule.clone(), pattern: pattern.to_owned() }
    }

    /// The command patterns allowed without asking.
    pub fn allowed_commands(&self) -> impl Iterator<Item = &String> {
        self.all()
            .filter(|(_, rule)| rule.target == Target::Command && rule.effect == Effect::Allow && !rule.once)
            .flat_map(|(_, rule)| &rule.patterns)
    }

    /// A one-time allow in the user's own file that covers every simple
    /// command of `line`.
    pub fn once(&self, line: &str) -> Option<Matched> {
        let parts = segments(line);
        self.user.iter().flat_map(|(path, rules)| rules.iter().map(move |rule| (path, rule))).find_map(|(path, rule)| {
            (rule.once && rule.effect == Effect::Allow && !parts.is_empty() && parts.iter().all(|part| rule.matches_command(part)))
                .then(|| Self::matched(path, rule, &rule.patterns[0]))
        })
    }

    /// The Never rule a command line runs into: any simple command of it,
    /// also past what only runs it (`sudo`, `timeout 5`), or a website it
    /// reaches.
    pub fn denied_command(&self, line: &str) -> Option<Matched> {
        for segment in segments(line) {
            let forms = [normalize(&segment), unwrapped(&segment)];
            for (path, rule) in self.all().filter(|(_, rule)| rule.effect == Effect::Deny && rule.target == Target::Command) {
                let found = rule.patterns.iter().find(|pattern| forms.iter().any(|form| command_matches(&normalize(pattern), form)));
                if let Some(pattern) = found {
                    return Some(Self::matched(path, rule, pattern));
                }
            }
            for url in urls(&words(&segment)) {
                if let Some(found) = self.site(&url).filter(|found| found.rule.effect == Effect::Deny) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// The rule that decides `url`: a Never before an allow.
    pub fn site(&self, url: &str) -> Option<Matched> {
        let host = host(url)?;
        let find = |effect: Effect| {
            self.all().filter(|(_, rule)| rule.effect == effect && !rule.once).find_map(|(path, rule)| {
                rule.matches_host(&host).then(|| {
                    let pattern = rule.patterns.iter().find(|pattern| site_matches(pattern, &host)).cloned().unwrap_or_default();
                    Self::matched(path, rule, &pattern)
                })
            })
        };
        find(Effect::Deny).or_else(|| find(Effect::Allow))
    }

    /// Whether a command line that uses the internet only reads allowed
    /// sites: each part of it that reaches the internet is a download
    /// (`curl`, `wget`, no data sent) from addresses an allow rule names,
    /// written out in full (no `$(…)` in it).
    pub fn allows_reading(&self, line: &str) -> Option<Matched> {
        let mut matched = None;
        for part in parts(line) {
            let words = words(&part.text);
            if command_category(&words) != Some(Category::Internet) {
                continue;
            }
            if !part.exact || !only_reads(&words) {
                return None;
            }
            let urls = urls(&words);
            if urls.is_empty() {
                return None;
            }
            for url in urls {
                let found = self.site(&url).filter(|found| found.rule.effect == Effect::Allow)?;
                matched.get_or_insert(found);
            }
        }
        matched
    }
}

/// Whether `pattern` names `host`: the same host or one under it
/// (`docs.rs` covers `www.docs.rs`), `*.x.com` any under x.com, `*` any.
pub fn site_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().to_lowercase();
    if pattern == "*" {
        return true;
    }
    let bare = pattern.strip_prefix("*.").unwrap_or(&pattern);
    host == bare || host.strip_suffix(bare).is_some_and(|rest| rest.ends_with('.'))
}

/// The host of `url` (`https://docs.rs/notify` → `docs.rs`), lower case.
pub fn host(url: &str) -> Option<String> {
    let url = url.trim().to_lowercase();
    let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let host = host.split(':').next()?.trim_end_matches('.');
    (!host.is_empty() && host.contains(|c: char| c.is_ascii_alphanumeric())).then(|| host.to_owned())
}

/// The web addresses among a command's words (including schemeless hosts
/// passed to download clients such as `curl example.com`).
pub(super) fn urls(words: &[String]) -> Vec<String> {
    let prog = words.first().map(|word| program(word)).unwrap_or_default();
    let web_client = matches!(prog.as_str(), "curl" | "wget" | "http" | "https");
    let mut out = Vec::new();
    let mut skip_next = false;
    for word in words.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        let cleaned = word.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        let lower = cleaned.to_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            out.push(cleaned.to_owned());
            continue;
        }
        if web_client {
            if word.starts_with('-') {
                // Flags that take a following argument (not a URL).
                if matches!(
                    word.as_str(),
                    "-H" | "--header"
                        | "-A"
                        | "--user-agent"
                        | "-o"
                        | "--output"
                        | "-O"
                        | "-u"
                        | "--user"
                        | "-X"
                        | "--request"
                        | "-d"
                        | "--data"
                        | "-F"
                        | "--form"
                        | "-T"
                        | "--upload-file"
                        | "-K"
                        | "--config"
                        | "-e"
                        | "--referer"
                        | "-b"
                        | "--cookie"
                        | "-c"
                        | "--cookie-jar"
                        | "-m"
                        | "--max-time"
                        | "--connect-timeout"
                ) {
                    skip_next = true;
                }
                continue;
            }
            if !word.starts_with('/')
                && !word.starts_with('.')
                && word.contains('.')
                && !word.contains('=')
                && let Some(h) = host(word)
                && h.contains('.')
            {
                out.push(word.clone());
            }
        }
    }
    out
}

/// Whether a download command only fetches: no data, form, upload, file write,
/// config file, chaining (`--next`), or method other than GET/HEAD.
pub(super) fn only_reads(words: &[String]) -> bool {
    let name = words.first().map(|word| program(word)).unwrap_or_default();
    if !matches!(name.as_str(), "curl" | "wget" | "invoke-webrequest" | "iwr" | "invoke-restmethod" | "irm" | "http" | "https") {
        return false;
    }
    let mut args = words.iter().skip(1);
    while let Some(raw) = args.next() {
        let lower = raw.to_lowercase();
        let long_opt = lower.split('=').next().unwrap_or(&lower);
        let sends_long = matches!(
            long_opt,
            "--data"
                | "--data-raw"
                | "--data-binary"
                | "--data-urlencode"
                | "--data-ascii"
                | "--json"
                | "--form"
                | "--form-string"
                | "--upload-file"
                | "--post-data"
                | "--post-file"
                | "--body-data"
                | "--body-file"
                | "--output"
                | "--output-document"
                | "--remote-name"
                | "--remote-name-all"
                | "--config"
                | "--next"
                | "-body"
                | "-infile"
                | "-outfile"
        ) || long_opt.starts_with("--data");
        // Single-dash short options (exact or attached argument, e.g. `-Ffile=@x`, `-o/tmp/a`).
        let sends_short = raw.starts_with('-')
            && !raw.starts_with("--")
            && raw.len() >= 2
            && matches!(raw.as_bytes()[1], b'd' | b'F' | b'T' | b'o' | b'O' | b'K');
        if sends_long || sends_short {
            return false;
        }
        // Method flags: `-X POST`, `-XPOST`, `--request=POST`, `--method PUT`, `-Method POST`.
        if raw.starts_with("-X") && raw.len() > 2 {
            let method = raw[2..].to_lowercase();
            if method != "get" && method != "head" {
                return false;
            }
        } else if let Some(val) =
            lower.strip_prefix("--request=").or_else(|| lower.strip_prefix("--method=")).or_else(|| lower.strip_prefix("-method="))
        {
            if val != "get" && val != "head" {
                return false;
            }
        } else if (raw == "-X" || matches!(lower.as_str(), "--request" | "--method" | "-method"))
            && args.next().is_none_or(|method| {
                let m = method.to_lowercase();
                m != "get" && m != "head"
            })
        {
            return false;
        }
    }
    true
}

/// The refusal a call stopped by a Never rule gets; the views know it by
/// [`STOPPED`].
pub fn refusal(pattern: &str) -> String {
    format!(
        "{STOPPED} `{pattern}` is never allowed (Settings › Agents › Permission rules). Don't do the same another way: \
         do what the task needs differently, or tell the user it needs this."
    )
}

/// What a refusal by a Never rule starts with.
pub const STOPPED: &str = "Stopped by the user's rule:";

/// The pattern a refusal by a Never rule names.
pub fn refused_pattern(output: &str) -> Option<&str> {
    output.trim_start().strip_prefix(STOPPED)?.trim_start().strip_prefix('`')?.split('`').next()
}

/// The first of `patterns` that allows a simple command of `line`.
pub fn allowing<'a>(mut patterns: impl Iterator<Item = &'a String>, line: &str) -> Option<String> {
    let parts: Vec<String> = segments(line).iter().map(|segment| normalize(segment)).collect();
    patterns.find(|pattern| parts.iter().any(|part| command_matches(&normalize(pattern), part))).cloned()
}

/// The ways Always allow offers to allow `command` from now on, narrowest
/// first: the exact command, the program and its subcommand with anything
/// after it (`cargo bench *`), any command of the program (`cargo *`).
/// Labels and the patterns of each: a chain (`a && b`) asks unless every
/// command in it is allowed, so its widths name each of them.
pub fn command_widths(command: &str) -> Vec<(String, Vec<String>)> {
    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut exact: Vec<String> = Vec::new();
    for segment in segments(command) {
        let words = words(&segment);
        let segment = normalize(&segment);
        if command_category(&words).is_some() && !exact.contains(&segment) {
            commands.push(words);
            exact.push(segment);
        }
    }
    let [words] = commands.as_slice() else {
        if exact.is_empty() {
            return Vec::new();
        }
        let mut names: Vec<String> = Vec::new();
        for words in &commands {
            let name = program(&words[0]);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let label = format!("Any {} command", list(&names));
        return vec![("This exact command".to_owned(), exact), (label, names.iter().map(|name| format!("{name} *")).collect())];
    };
    let mut out = vec![("This exact command".to_owned(), exact)];
    let Some(first) = words.first() else { return out };
    let name = program(first);
    if let Some(sub) = words.get(1).filter(|word| !word.starts_with('-') && words.len() > 2) {
        out.push((format!("{name} {sub}, anything after it"), vec![format!("{name} {sub} *")]));
    }
    if words.len() > 1 {
        out.push((format!("Any {name} command"), vec![format!("{name} *")]));
    }
    out
}

/// `a`, `a or b`, `a, b or c`.
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// How many times each pattern let a call through, and what ran without
/// asking this past week.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub counts: BTreeMap<String, u64>,
    #[serde(default)]
    pub ran: Vec<Ran>,
}

/// A call that ran without asking.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ran {
    /// When (Unix seconds).
    pub at: u64,
    /// The command, the address or the file.
    pub what: String,
    /// `command`, `site`, `edit`, `delete` or `tool`.
    pub kind: String,
    /// The project it ran in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
    /// The rule's pattern that allowed it, if one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

/// How long what ran is kept.
const WEEK: u64 = 7 * 24 * 60 * 60;
/// The most calls kept.
const KEEP: usize = 2000;

fn usage_file(agent_dir: &Path) -> PathBuf {
    agent_dir.join("permissions-used.json")
}

static USAGE: Mutex<()> = Mutex::new(());

/// What ran without asking, as `agent_dir` keeps it.
pub fn usage(agent_dir: &Path) -> Usage {
    std::fs::read_to_string(usage_file(agent_dir)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

/// Note that `ran` ran without asking (counting its pattern), and drop
/// what is older than a week.
pub fn record(agent_dir: &Path, ran: Ran) {
    let _lock = USAGE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut usage = usage(agent_dir);
    if let Some(pattern) = &ran.pattern {
        *usage.counts.entry(pattern.clone()).or_default() += 1;
    }
    let since = ran.at.saturating_sub(WEEK);
    usage.ran.retain(|old| old.at >= since);
    usage.ran.push(ran);
    let over = usage.ran.len().saturating_sub(KEEP);
    usage.ran.drain(..over);
    if let Ok(text) = serde_json::to_string(&usage) {
        let _ = std::fs::write(usage_file(agent_dir), text);
    }
}

/// Consume a one-time rule: remove it from its file.
pub fn use_once(matched: &Matched) {
    let _ = remove(&matched.file, &matched.rule);
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::session::testing::TempDir;

    fn rule(target: Target, effect: Effect, patterns: &[&str]) -> Rule {
        Rule::new(target, effect, patterns.iter().map(|pattern| (*pattern).to_owned()).collect(), None)
    }

    #[test]
    fn rules_are_read_from_the_project_and_the_user() {
        let (project, user) = (TempDir::new(), TempDir::new());
        add(&project_file(project.path()), rule(Target::Command, Effect::Allow, &["cargo  bench *"])).unwrap();
        add(&user_file(user.path()), rule(Target::Command, Effect::Deny, &["rm -rf *"])).unwrap();
        super::super::trust::set(user.path(), project.path(), true).unwrap();
        let added = Added::load(Some(user.path()), Some(project.path()));
        assert_eq!(added.allowed_commands().collect::<Vec<_>>(), ["cargo bench *"]);
        let denied = added.denied_command("cd x && rm -rf target/").expect("the user's Never");
        assert_eq!(denied.pattern, "rm -rf *");
        assert_eq!(denied.file, user_file(user.path()));
        assert!(added.denied_command("rm notes.txt").is_none());
        assert!(Added::load(Some(user.path()), None).allowed_commands().next().is_none(), "another project has none of dove's");
    }

    #[test]
    fn allowing_what_was_never_allowed_takes_the_never_away() {
        let dir = TempDir::new();
        let path = project_file(dir.path());
        add(&path, rule(Target::Command, Effect::Deny, &["git push --force *", "rm -rf *"])).unwrap();
        add(&path, rule(Target::Command, Effect::Allow, &["rm -rf *"])).unwrap();
        add(&path, rule(Target::Command, Effect::Allow, &["rm -rf *"])).unwrap();
        let rules = load(&path);
        assert_eq!(rules.len(), 2, "no rule twice: {rules:?}");
        assert_eq!(rules[0].patterns, ["git push --force *"]);
        assert!(remove(&path, &rules[1].clone()).unwrap());
        assert!(remove(&path, &rules[0].clone()).unwrap());
        assert!(!path.exists(), "no rules, no file");
    }

    #[test]
    fn sites_match_their_subdomains_and_a_never_wins() {
        let dir = TempDir::new();
        let path = user_file(dir.path());
        add(&path, rule(Target::Site, Effect::Allow, &["https://docs.rs/notify", "*"])).unwrap();
        add(&path, rule(Target::Site, Effect::Deny, &["pastebin.com"])).unwrap();
        let added = Added::load(Some(dir.path()), None);
        assert_eq!(added.site("https://www.docs.rs/x").map(|found| found.pattern), Some("docs.rs".into()));
        assert_eq!(added.site("https://pastebin.com/raw/1").map(|found| found.rule.effect), Some(Effect::Deny));
        assert!(!site_matches("docs.rs", "notdocs.rs"));
        assert!(site_matches("*.github.com", "api.github.com"));
        assert!(added.allows_reading("curl -sL https://docs.rs/notify/7.0").is_some());
        assert!(added.allows_reading("curl -d @secrets.txt https://docs.rs/x").is_none(), "sending data is not reading");
        assert!(added.allows_reading("curl -X POST https://docs.rs/x").is_none());
        assert!(added.denied_command("curl https://pastebin.com/raw/1").is_some());
    }

    #[test]
    fn a_one_time_rule_covers_the_whole_line_only() {
        let dir = TempDir::new();
        let path = user_file(dir.path());
        let mut once = rule(Target::Command, Effect::Allow, &["rm -rf target/"]);
        once.once = true;
        add(&path, once).unwrap();
        let added = Added::load(Some(dir.path()), None);
        assert!(added.allowed_commands().next().is_none(), "it allows nothing for good");
        assert!(added.once("rm -rf target/ && rm -rf ~").is_none());
        let found = added.once("rm  -rf target/").expect("the exact command");
        use_once(&found);
        assert!(Added::load(Some(dir.path()), None).once("rm -rf target/").is_none(), "used up");
    }

    #[test]
    fn always_allow_offers_three_widths() {
        let widths: Vec<Vec<String>> = command_widths("cargo bench -p dove-git gutter").into_iter().map(|(_, patterns)| patterns).collect();
        assert_eq!(widths, [vec!["cargo bench -p dove-git gutter"], vec!["cargo bench *"], vec!["cargo *"]]);
        assert_eq!(command_widths("cd crates && cargo test")[0].1, ["cargo test"]);
        assert_eq!(command_widths("ls").len(), 1);
        assert_eq!(command_widths("cargo bench -p dove-git gutter")[1].0, "cargo bench, anything after it");
    }

    #[test]
    fn always_allow_on_a_chain_covers_every_command_in_it() {
        let widths = command_widths("python3 -m py_compile notes.py && python3 notes.py add hi && echo ok && cat notes.json");
        let labels: Vec<&str> = widths.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(labels, ["This exact command", "Any python3, echo or cat command"]);
        assert_eq!(widths[0].1, ["python3 -m py_compile notes.py", "python3 notes.py add hi", "echo ok", "cat notes.json"]);
        assert_eq!(widths[1].1, ["python3 *", "echo *", "cat *"]);
    }

    #[test]
    fn usage_counts_patterns_and_forgets_after_a_week() {
        let dir = TempDir::new();
        let ran = |at: u64, pattern: Option<&str>| Ran {
            at,
            what: "cargo test".into(),
            kind: "command".into(),
            project: None,
            pattern: pattern.map(Into::into),
        };
        record(dir.path(), ran(1, Some("cargo test *")));
        record(dir.path(), ran(WEEK + 10, Some("cargo test *")));
        record(dir.path(), ran(WEEK + 20, None));
        let usage = usage(dir.path());
        assert_eq!(usage.counts["cargo test *"], 2);
        assert_eq!(usage.ran.len(), 2, "the first is over a week old");
    }

    #[test]
    fn refusals_name_their_pattern() {
        assert_eq!(refused_pattern(&refusal("rm -rf *")), Some("rm -rf *"));
        assert_eq!(refused_pattern("Not run: the user denied permission"), None);
    }

    #[test]
    fn a_project_the_user_has_not_said_yes_to_only_adds_never_rules() {
        let (project, user) = (TempDir::new(), TempDir::new());
        let file = project_file(project.path());
        add(&file, rule(Target::Command, Effect::Allow, &["cargo bench *"])).unwrap();
        add(&file, rule(Target::Site, Effect::Allow, &["*"])).unwrap();
        add(&file, rule(Target::Command, Effect::Deny, &["git clean *"])).unwrap();
        let mut once = rule(Target::Command, Effect::Allow, &["*"]);
        once.once = true;
        add(&file, once).unwrap();
        let added = Added::load(Some(user.path()), Some(project.path()));
        assert!(added.allowed_commands().next().is_none(), "its allows wait for the user's yes");
        assert!(added.site("https://example.com").is_none());
        assert!(added.once("git push --force").is_none(), "a one-time allow counts only from the user's file");
        assert!(added.denied_command("git clean -fdx").is_some(), "its Never rules apply");
        super::super::trust::set(user.path(), project.path(), true).unwrap();
        let added = Added::load(Some(user.path()), Some(project.path()));
        assert_eq!(added.allowed_commands().collect::<Vec<_>>(), ["cargo bench *"]);
        assert!(added.site("https://example.com").is_some());
        assert!(added.once("git push --force").is_none(), "nor once the project is trusted");
    }

    #[test]
    fn a_never_rule_sees_past_wrappers_and_into_what_a_line_runs() {
        let user = TempDir::new();
        add(&user_file(user.path()), rule(Target::Command, Effect::Deny, &["rm -rf *", "touch *"])).unwrap();
        add(&user_file(user.path()), rule(Target::Site, Effect::Allow, &["docs.rs"])).unwrap();
        let added = Added::load(Some(user.path()), None);
        for line in [
            "sudo rm -rf x",
            "timeout 5 rm -rf x",
            "sudo -u bob rm -rf x",
            "echo $(rm -rf x)",
            "bash -c 'rm -rf x'",
            "bash -cx 'touch escaped_cx.txt'",
            "bash -ce 'touch escaped_ce.txt'",
            "bash -xc 'touch escaped_xc.txt'",
            "bash -ec 'touch escaped_ec.txt'",
            "bash -o errexit -cx 'touch escaped_o.txt'",
            "bash -co errexit 'touch escaped_co.txt'",
            "bash -cx -- 'touch escaped_dash.txt'",
            "sh -ceu 'touch escaped_sh.txt'",
            "eval rm -rf x",
        ] {
            assert!(added.denied_command(line).is_some(), "{line}");
        }
        assert!(added.denied_command("bash -- -c 'touch not_a_script.txt'").is_none());
        assert!(added.denied_command("bash script.sh -cx 'touch not_a_script.txt'").is_none());
        assert!(added.denied_command("rm -r x").is_none());
        assert!(added.allows_reading("curl https://docs.rs/serde").is_some());
        assert!(added.allows_reading("curl https://docs.rs/$(cat notes.txt)").is_none(), "an address only known as it runs");
    }

    #[test]
    fn a_file_that_cant_be_read_is_left_as_it_is_and_reported() {
        let user = TempDir::new();
        let file = user_file(user.path());
        let broken = r#"{"rules": [{"target": "command", "effect": "deny", "patterns": ["rm -rf *"]},]}"#;
        user.write("permissions.json", broken);
        assert!(load(&file).is_empty());
        assert!(unreadable(&file).is_some());
        assert!(add(&file, rule(Target::Command, Effect::Allow, &["cargo test *"])).is_err());
        assert!(remove(&file, &rule(Target::Command, Effect::Deny, &["rm -rf *"])).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), broken, "nothing written over it");
        assert_eq!(Added::load(Some(user.path()), None).unreadable, vec![file]);
        assert!(unreadable(&user_file(TempDir::new().path())).is_none(), "a missing file is no rules, not a broken one");
    }
}
