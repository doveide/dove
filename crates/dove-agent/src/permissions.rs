//! What agents may do without asking, by kind of action (Settings › Agents
//! and Settings › Tools and MCP servers): edit files, run commands, delete
//! files, use the internet, push or publish, and MCP tools that only read
//! or that change things (each server may override those two). Commands
//! the user listed (exact, or patterns with `*`) never ask.
//!
//! `approvals` in `agent_dir/config.json`: `edit`, `run`, `delete`,
//! `internet`, `publish` (`allow` | `ask` | `deny`), `allowedCommands` (a
//! list), `mcp.read`, `mcp.change` and `mcp.servers.<name>.{read, change}`.
//! Unset, edits are allowed (asked for under the old `ask` mode), commands,
//! deletes, the internet and pushes/publishing ask, MCP tools that only
//! read are allowed and the rest ask.
//!
//! Tools of dove's binary analysis server (Zword) are judged by name
//! ([`binary`]): reading counts as an MCP tool that only reads, and
//! `approvals.binary.{change, emulate, debug, libraries, write}` decide the
//! rest. Unset, changing names and types is allowed and the others ask.

pub mod binary;
pub mod request;
pub mod rules;
pub mod trust;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::SystemTime,
};

use serde_json::{Map, Value};

use crate::{approval::Policy, tools::Tier};

/// A kind of action a call is judged as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Edit,
    Run,
    Delete,
    Internet,
    /// Pushing or publishing (git push, pull requests, publishing packages).
    Publish,
    McpRead,
    McpChange,
    /// Saving names, comments, types or functions of a binary in Zword's
    /// store.
    BinaryChange,
    /// Running a binary's code in Zword's emulator.
    BinaryEmulate,
    /// Starting or driving a program under Zword's debugger.
    BinaryDebug,
    /// Reading static libraries installed on this machine to name a
    /// binary's library functions.
    BinaryLibraries,
    /// Writing a file from a binary: a patched copy, annotations for
    /// another tool.
    BinaryWrite,
}

impl Category {
    /// Whether it is one of the binary analysis actions (Settings › Binary
    /// analysis).
    pub fn is_binary(self) -> bool {
        matches!(
            self,
            Category::BinaryChange | Category::BinaryEmulate | Category::BinaryDebug | Category::BinaryLibraries | Category::BinaryWrite
        )
    }

    /// What the action is, for a refusal ("Deleting files is set to Never").
    fn doing(self) -> &'static str {
        match self {
            Category::Edit => "Editing files",
            Category::Run => "Running commands",
            Category::Delete => "Deleting files",
            Category::Internet => "Using the internet",
            Category::Publish => "Pushing or publishing",
            Category::McpRead => "Tools that only read",
            Category::McpChange => "Tools that change things",
            Category::BinaryChange => "Changing names and types in binaries",
            Category::BinaryEmulate => "Running code in the emulator",
            Category::BinaryDebug => "Using the debugger on binaries",
            Category::BinaryLibraries => "Reading the libraries on this computer",
            Category::BinaryWrite => "Writing files from binaries",
        }
    }
}

/// The binary analysis policies (`approvals.binary`; `None`: the default).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BinaryRules {
    pub change: Option<Policy>,
    pub emulate: Option<Policy>,
    pub debug: Option<Policy>,
    pub libraries: Option<Policy>,
    pub write: Option<Policy>,
}

/// An MCP server's own read and change policies (`None`: the shared one).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpRules {
    pub read: Option<Policy>,
    pub change: Option<Policy>,
}

/// The user's rules; `None` fields take their defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    pub edit: Option<Policy>,
    pub run: Option<Policy>,
    pub delete: Option<Policy>,
    pub internet: Option<Policy>,
    pub publish: Option<Policy>,
    pub allowed_commands: Vec<String>,
    pub mcp: McpRules,
    pub mcp_servers: BTreeMap<String, McpRules>,
    pub binary: BinaryRules,
}

/// How one call is judged: the strictest policy among its actions, and the
/// action it comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub policy: Policy,
    /// `None` for a call that only reads (nothing to ask about).
    pub category: Option<Category>,
}

impl Rules {
    /// Parse permission rules from a resolved `dove-config` dotted settings map.
    pub fn from_resolved_map(map: &Map<String, Value>) -> Self {
        use dove_config::agent::keys;
        let policy = |value: Option<&Value>| value.and_then(Value::as_str).and_then(Policy::parse);
        let mcp_rules = |value: Option<&Value>| McpRules {
            read: policy(value.and_then(|value| value.get("read"))),
            change: policy(value.and_then(|value| value.get("change"))),
        };
        let mut mcp_servers: BTreeMap<String, McpRules> = map
            .get(keys::MCP_SERVER_APPROVALS)
            .and_then(Value::as_object)
            .map(|servers| servers.iter().map(|(name, rules)| (name.clone(), mcp_rules(Some(rules)))).collect())
            .unwrap_or_default();
        if let Some(binary_read) = policy(map.get(keys::BINARY_READ)) {
            mcp_servers.entry(binary::SERVER.to_owned()).or_default().read = Some(binary_read);
        }
        Self {
            edit: policy(map.get(keys::ALLOW_EDIT)),
            run: policy(map.get(keys::ALLOW_RUN)),
            delete: policy(map.get(keys::ALLOW_DELETE)),
            internet: policy(map.get(keys::ALLOW_INTERNET)),
            publish: policy(map.get(keys::ALLOW_PUSH)),
            allowed_commands: map
                .get(keys::ALLOWED_COMMANDS)
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Value::as_str).map(normalize).filter(|command| !command.is_empty()).collect())
                .unwrap_or_default(),
            mcp: McpRules { read: policy(map.get(keys::TOOLS_READ)), change: policy(map.get(keys::TOOLS_CHANGE)) },
            mcp_servers,
            binary: BinaryRules {
                change: policy(map.get(keys::BINARY_CHANGE)),
                emulate: policy(map.get(keys::BINARY_EMULATE)),
                debug: policy(map.get(keys::BINARY_DEBUG)),
                libraries: policy(map.get(keys::BINARY_LIBRARIES)),
                write: policy(map.get(keys::BINARY_WRITE)),
            },
        }
    }

    /// `approvals` of `config.json`.
    pub fn from_json(approvals: Option<&Value>) -> Self {
        let Some(approvals) = approvals else { return Self::default() };
        let policy = |value: Option<&Value>| value.and_then(Value::as_str).and_then(Policy::parse);
        let mcp_rules = |value: Option<&Value>| McpRules {
            read: policy(value.and_then(|value| value.get("read"))),
            change: policy(value.and_then(|value| value.get("change"))),
        };
        let mcp = approvals.get("mcp");
        let binary = |key: &str| policy(approvals.get("binary").and_then(|binary| binary.get(key)));
        Self {
            edit: policy(approvals.get("edit")),
            run: policy(approvals.get("run")),
            delete: policy(approvals.get("delete")),
            internet: policy(approvals.get("internet")),
            publish: policy(approvals.get("publish").or_else(|| approvals.get("push"))),
            allowed_commands: approvals
                .get("allowedCommands")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Value::as_str).map(normalize).filter(|command| !command.is_empty()).collect())
                .unwrap_or_default(),
            mcp: mcp_rules(mcp),
            mcp_servers: mcp
                .and_then(|mcp| mcp.get("servers"))
                .and_then(Value::as_object)
                .map(|servers| servers.iter().map(|(name, rules)| (name.clone(), mcp_rules(Some(rules)))).collect())
                .unwrap_or_default(),
            binary: BinaryRules {
                change: binary("change"),
                emulate: binary("emulate"),
                debug: binary("debug"),
                libraries: binary("libraries"),
                write: binary("write"),
            },
        }
    }

    /// The policy of `category` (an MCP one for `server`); `ask_edits`:
    /// edits ask unless set (the old `ask` mode).
    pub fn policy(&self, category: Category, server: Option<&str>, ask_edits: bool) -> Policy {
        let own = server.and_then(|server| self.mcp_servers.get(server));
        match category {
            Category::Edit => self.edit.unwrap_or(if ask_edits { Policy::Prompt } else { Policy::Allow }),
            Category::Run => self.run.unwrap_or(Policy::Prompt),
            Category::Delete => self.delete.unwrap_or(Policy::Prompt),
            Category::Internet => self.internet.unwrap_or(Policy::Prompt),
            Category::Publish => self.publish.unwrap_or(Policy::Prompt),
            Category::McpRead => own.and_then(|own| own.read).or(self.mcp.read).unwrap_or(Policy::Allow),
            Category::McpChange => own.and_then(|own| own.change).or(self.mcp.change).unwrap_or(Policy::Prompt),
            Category::BinaryChange => self.binary.change.unwrap_or(Policy::Allow),
            Category::BinaryEmulate => self.binary.emulate.unwrap_or(Policy::Prompt),
            Category::BinaryDebug => self.binary.debug.unwrap_or(Policy::Prompt),
            Category::BinaryLibraries => self.binary.libraries.unwrap_or(Policy::Prompt),
            Category::BinaryWrite => self.binary.write.unwrap_or(Policy::Prompt),
        }
    }

    /// Whether `command` (one simple command) is one of the allowed ones,
    /// the user's or the `project`'s.
    pub fn allows_command(&self, command: &str, project: &[String]) -> bool {
        let command = normalize(command);
        self.allowed_commands.iter().chain(project).any(|pattern| command_matches(&normalize(pattern), &command))
    }
}

/// What the project at `cwd` sets for agents in its `.dove/settings.json`
/// (dove's project settings, committed with it): commands it allows on top
/// of the user's, and policies over the user's ("Only in <project>" on
/// Settings › Agents).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectRules {
    pub commands: Vec<String>,
    pub edit: Option<Policy>,
    pub run: Option<Policy>,
    pub delete: Option<Policy>,
    pub internet: Option<Policy>,
    pub publish: Option<Policy>,
    /// `binary.allow.{change, emulate, debug, libraries, write}` (Settings ›
    /// Binary analysis; "Allow for this project" on a request's card).
    pub binary: BinaryRules,
}

impl ProjectRules {
    /// `rules` with this project's policies over the user's: in a project
    /// you trust they replace yours, elsewhere only a stricter one applies.
    pub fn over<'a>(&self, rules: &'a Rules, trusted: bool) -> std::borrow::Cow<'a, Rules> {
        if self.edit.is_none()
            && self.run.is_none()
            && self.delete.is_none()
            && self.internet.is_none()
            && self.publish.is_none()
            && self.binary == BinaryRules::default()
        {
            return std::borrow::Cow::Borrowed(rules);
        }
        let pick = |project: Option<Policy>, user: Option<Policy>, category: Category| match project {
            Some(project) if trusted || strictness(project) > strictness(rules.policy(category, None, false)) => Some(project),
            _ => user,
        };
        let mut out = rules.clone();
        out.edit = pick(self.edit, rules.edit, Category::Edit);
        out.run = pick(self.run, rules.run, Category::Run);
        out.delete = pick(self.delete, rules.delete, Category::Delete);
        out.internet = pick(self.internet, rules.internet, Category::Internet);
        out.publish = pick(self.publish, rules.publish, Category::Publish);
        out.binary = BinaryRules {
            change: pick(self.binary.change, rules.binary.change, Category::BinaryChange),
            emulate: pick(self.binary.emulate, rules.binary.emulate, Category::BinaryEmulate),
            debug: pick(self.binary.debug, rules.binary.debug, Category::BinaryDebug),
            libraries: pick(self.binary.libraries, rules.binary.libraries, Category::BinaryLibraries),
            write: pick(self.binary.write, rules.binary.write, Category::BinaryWrite),
        };
        std::borrow::Cow::Owned(out)
    }
}

/// The [`ProjectRules`] of the project at `cwd`. Read again when the file
/// changes.
pub fn project_rules(cwd: &Path) -> Arc<ProjectRules> {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, (Option<SystemTime>, Arc<ProjectRules>)>>> = LazyLock::new(Mutex::default);
    let path = dove_config::paths::project_settings_file(cwd);
    let stamp = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok();
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((known, rules)) = cache.get(&path)
        && *known == stamp
    {
        return rules.clone();
    }
    let root: Option<Value> = std::fs::read_to_string(&path).ok().and_then(|text| dove_config::jsonc::parse_value(&text).ok());
    let policy = |id: &str| root.as_ref().and_then(|root| root.get(id)).and_then(Value::as_str).and_then(Policy::parse);
    let rules = Arc::new(ProjectRules {
        commands: root
            .as_ref()
            .and_then(|root| root.get("agents.allowed_commands").and_then(Value::as_array))
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(normalize))
            .filter(|command| !command.is_empty())
            .collect(),
        edit: policy("agents.allow.edit"),
        run: policy("agents.allow.run"),
        delete: policy("agents.allow.delete"),
        internet: policy("agents.allow.internet"),
        publish: policy("agents.allow.push"),
        binary: BinaryRules {
            change: policy("binary.allow.change"),
            emulate: policy("binary.allow.emulate"),
            debug: policy("binary.allow.debug"),
            libraries: policy("binary.allow.libraries"),
            write: policy("binary.allow.write"),
        },
    });
    cache.insert(path, (stamp, rules.clone()));
    rules
}

impl Rules {
    /// Judge a call of `tool` with `args` whose tier is `tier`. An
    /// `mcp__<server>_…` tool takes its server's own rules when it has some;
    /// Zword's are judged by what they do ([`binary::category`]).
    pub fn judge(&self, tool: &str, args: &Value, tier: Tier, ask_edits: bool, project: &[String]) -> Verdict {
        let read = Verdict { policy: Policy::Allow, category: None };
        let one = |category: Category, server: Option<&str>| Verdict {
            policy: self.policy(category, server, ask_edits),
            category: Some(category),
        };
        if let Some(command) = shell_command(tool, args) {
            return self.judge_command(command, ask_edits, project);
        }
        if let Some(category) = binary::category(tool, args) {
            return one(category, Some(binary::SERVER));
        }
        if tool.starts_with("mcp__") {
            let server = mcp_server(tool, self.mcp_servers.keys());
            return one(if tier == Tier::Read { Category::McpRead } else { Category::McpChange }, server);
        }
        match tool {
            // A write the loop judged harmless (the session's scratch files).
            "edit" | "write" if tier == Tier::Read => read,
            "edit" | "write" if deletes_a_file(args) => one(Category::Delete, None),
            "edit" | "write" => one(Category::Edit, None),
            "web" => one(Category::Internet, None),
            "browser" if browser_urls(args).into_iter().any(|url| !is_local_url(url)) => one(Category::Internet, None),
            _ => match tier {
                Tier::Read => read,
                Tier::Write => one(Category::Edit, None),
                Tier::Exec => one(Category::Run, None),
            },
        }
    }

    /// A command line: each simple command in it is judged, the strictest
    /// wins. An allowed command skips its action's policy, except a push
    /// and one with a part only known as it runs (`cargo test $(…)`).
    fn judge_command(&self, line: &str, ask_edits: bool, project: &[String]) -> Verdict {
        let mut verdict: Option<Verdict> = None;
        let parts = parts(line);
        for part in &parts {
            let words = words(&part.text);
            let Some(category) = command_category(&words) else { continue };
            let policy = if category != Category::Publish && part.exact && self.allows_command(&part.text, project) {
                Policy::Allow
            } else {
                self.policy(category, None, ask_edits)
            };
            let this = Verdict { policy, category: Some(category) };
            verdict = Some(match verdict {
                // At the same strictness a push names the line.
                Some(was) if strictness(was.policy) > strictness(this.policy) => was,
                Some(was) if strictness(was.policy) == strictness(this.policy) && this.category != Some(Category::Publish) => was,
                _ => this,
            });
        }
        // A line of nothing but `cd`s still runs a command.
        verdict.unwrap_or(Verdict {
            policy: if parts.iter().all(|part| part.exact) && self.allows_command(line, project) {
                Policy::Allow
            } else {
                self.policy(Category::Run, None, ask_edits)
            },
            category: Some(Category::Run),
        })
    }
}

/// The refusal a call set to Never gets.
pub fn refusal(category: Category) -> String {
    let page = if category.is_binary() { "Binary analysis" } else { "Agents" };
    format!("{} is set to Never in Settings › {page}. Find another way to do this, or ask the user to do it.", category.doing())
}

fn strictness(policy: Policy) -> u8 {
    match policy {
        Policy::Allow => 0,
        Policy::Prompt => 1,
        Policy::Deny => 2,
    }
}

/// Words joined by single spaces, without what only joins output streams
/// (`2>&1`, `>&2`, `<&0`): a rule covers a command with or without them.
fn normalize(command: &str) -> String {
    command.split_whitespace().filter(|word| !joins_streams(word)).collect::<Vec<_>>().join(" ")
}

/// Whether `word` only points one stream at another (`2>&1`, `1>&2`,
/// `>&2`, `<&0`, `2>&-`), touching no file.
fn joins_streams(word: &str) -> bool {
    let rest = word.trim_start_matches(|c: char| c.is_ascii_digit());
    let Some(target) = rest.strip_prefix(">&").or_else(|| rest.strip_prefix("<&")) else { return false };
    target == "-" || !target.is_empty() && target.bytes().all(|b| b.is_ascii_digit())
}

/// `pattern` (normalized) against `command` (normalized): `*` stands for
/// anything, and a trailing ` *` also matches nothing (`cargo test *`
/// allows `cargo test`).
pub fn command_matches(pattern: &str, command: &str) -> bool {
    if let Some(stem) = pattern.strip_suffix(" *")
        && glob(stem, command)
    {
        return true;
    }
    glob(pattern, command)
}

fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !text.starts_with(first) || text.len() < first.len() + last.len() || !text.ends_with(last) {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// How deep commands given to a shell or `eval` (`bash -c '…'`) are
/// followed.
const MAX_DEPTH: usize = 4;

/// One simple command of a command line.
struct Part {
    /// As written, with its redirections.
    text: String,
    /// Whether the text is all it runs: false when some of it is only known
    /// as it runs (`$(…)`, backticks, `<(…)`) or the line doesn't parse.
    exact: bool,
}

/// The simple commands of a command line as the shell runs them: those
/// joined by `&&`, `||`, `;`, `|`, `&` and new lines, those inside `$(…)`,
/// backticks and `<(…)`, and those given to a shell or `eval` to run
/// (`bash -c '…'`). The `&` of a redirection (`2>&1`, `<&0`, `&>file`)
/// separates nothing, and a comment runs nothing.
fn parts(line: &str) -> Vec<Part> {
    let mut out = Vec::new();
    collect_parts(line, 0, &mut out);
    out
}

fn collect_parts(source: &str, depth: usize, out: &mut Vec<Part>) {
    if depth > MAX_DEPTH || source.trim().is_empty() {
        return;
    }
    let mut parser = tree_sitter::Parser::new();
    let tree = parser.set_language(&tree_sitter_bash::LANGUAGE.into()).ok().and_then(|()| parser.parse(source, None));
    let Some(tree) = tree else {
        out.push(Part { text: source.trim().to_owned(), exact: false });
        return;
    };
    let root = tree.root_node();
    let broken = root.has_error();
    if broken {
        // What doesn't parse is judged whole too, and never as allowed.
        out.push(Part { text: source.trim().to_owned(), exact: false });
    }
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        let children: Vec<_> = node.children(&mut cursor).collect();
        stack.extend(children.into_iter().rev());
        if node.kind() != "command" {
            continue;
        }
        // Its redirections: its own, and a pipeline's that end with it.
        let (mut at, mut end, mut redirects) = (node, node.end_byte(), vec![node]);
        while let Some(parent) = at.parent() {
            match parent.kind() {
                "pipeline" if at.next_named_sibling().is_none() => {}
                "redirected_statement" if parent.child_by_field_name("body") == Some(at) => {
                    end = parent.end_byte();
                    let mut cursor = parent.walk();
                    redirects.extend(parent.children_by_field_name("redirect", &mut cursor));
                }
                _ => break,
            }
            at = parent;
        }
        let text = source.get(node.start_byte()..end).unwrap_or_default().trim().to_owned();
        let substitutes = {
            let mut found = false;
            while let Some(next) = redirects.pop() {
                found |= matches!(next.kind(), "command_substitution" | "process_substitution");
                let mut cursor = next.walk();
                redirects.extend(next.children(&mut cursor));
            }
            found
        };
        let words = words(&text);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let start = crate::tools::bash::command_start(&words);
        let script = words.get(start).and_then(|name| match program(name).as_str() {
            "eval" => Some(words[start + 1..].join(" ")),
            name => crate::tools::bash::shell_script(name, &words[start + 1..]),
        });
        out.push(Part { text, exact: !broken && !substitutes });
        if let Some(script) = script {
            collect_parts(&script, depth + 1, out);
        }
    }
}

/// The text of each of [`parts`].
fn segments(line: &str) -> Vec<String> {
    parts(line).into_iter().map(|part| part.text).collect()
}

/// `segment` past what only runs it (`sudo`, `env X=1`, `timeout 5`…), as
/// a Never rule also stops it.
fn unwrapped(segment: &str) -> String {
    let words = words(segment);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    words[crate::tools::bash::command_start(&words)..].join(" ")
}

/// A simple command's words, quotes removed.
fn words(segment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for c in segment.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => current.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                any = true;
            }
            None if c.is_whitespace() => {
                if !current.is_empty() || any {
                    out.push(std::mem::take(&mut current));
                }
                any = false;
            }
            None => current.push(c),
        }
    }
    if !current.is_empty() || any {
        out.push(current);
    }
    out
}

/// The program's name: lower case, no folder, no `.exe`/`.cmd`.
fn program(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stem) = name.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    name
}

/// What a simple command does; `None` for one that only moves around
/// (`cd`) or is empty.
fn command_category(words: &[String]) -> Option<Category> {
    // Skip `FOO=bar`, `sudo -u bob`, `env`, `timeout 5` and the like before the program.
    let at = crate::tools::bash::command_start(&words.iter().map(String::as_str).collect::<Vec<_>>());
    let name = program(words.get(at)?);
    let args: Vec<String> = words[at + 1..].iter().map(|word| word.to_lowercase()).collect();
    // The first argument that isn't an option (`git -C dir push` → push).
    let sub = |skip_values: &[&str]| -> Option<(usize, &str)> {
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if skip_values.contains(&arg.as_str()) {
                i += 2;
                continue;
            }
            if !arg.starts_with('-') {
                return Some((i, arg.as_str()));
            }
            i += 1;
        }
        None
    };
    let first = || sub(&[]).map(|(_, word)| word);
    let second = || sub(&[]).and_then(|(i, _)| args[i + 1..].iter().find(|arg| !arg.starts_with('-')).map(String::as_str));
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    use Category::*;
    let category = match name.as_str() {
        "cd" | "pushd" | "popd" | "set-location" | "sl" => return None,
        "rm" | "rmdir" | "rd" | "del" | "erase" | "unlink" | "shred" | "remove-item" | "ri" | "trash" => Delete,
        "find" if has("-delete") || args.windows(2).any(|pair| pair[0] == "-exec" && program(&pair[1]) == "rm") => Delete,
        // Arguments are lower case here: `-c` stands for git's `-C` and `-c`.
        "git" => match sub(&["-c", "--git-dir", "--work-tree"]).map(|(_, word)| word) {
            Some("push" | "send-email" | "request-pull") => Publish,
            Some("rm" | "clean") => Delete,
            Some("clone" | "fetch" | "pull" | "ls-remote" | "submodule" | "remote" | "lfs") => Internet,
            _ => Run,
        },
        "gh" => match (first(), second()) {
            (Some("pr"), Some("create" | "merge" | "comment" | "review" | "close" | "edit" | "ready" | "reopen")) => Publish,
            (Some("issue"), Some("create" | "comment" | "close" | "edit" | "reopen" | "delete" | "transfer")) => Publish,
            (Some("release"), Some("create" | "upload" | "edit" | "delete")) => Publish,
            (Some("repo"), Some("create" | "delete" | "edit" | "fork" | "rename" | "archive")) => Publish,
            (Some("gist"), Some("create" | "edit" | "delete")) => Publish,
            (Some("workflow"), Some("run" | "enable" | "disable")) => Publish,
            (Some("api"), _) => {
                let method = args.windows(2).find(|pair| pair[0] == "-x" || pair[0] == "--method").map(|pair| pair[1].clone());
                let fields = args.iter().any(|arg| matches!(arg.as_str(), "-f" | "-F" | "--field" | "--raw-field" | "--input"));
                match method.as_deref() {
                    Some("get") => Internet,
                    Some(_) => Publish,
                    None if fields => Publish,
                    None => Internet,
                }
            }
            _ => Internet,
        },
        "cargo" => match first() {
            Some("publish" | "yank" | "owner") => Publish,
            Some("install" | "add" | "fetch" | "update" | "search" | "login") => Internet,
            _ => Run,
        },
        "npm" | "pnpm" | "bun" => match first() {
            Some("publish" | "unpublish" | "deprecate" | "dist-tag") => Publish,
            Some("install" | "i" | "ci" | "add" | "update" | "up" | "upgrade" | "exec" | "dlx" | "x" | "create" | "init" | "login") => {
                Internet
            }
            None if name != "npm" => Internet,
            _ => Run,
        },
        "yarn" => match (first(), second()) {
            (Some("publish"), _) | (Some("npm"), Some("publish")) => Publish,
            (None | Some("install" | "add" | "upgrade" | "up" | "dlx" | "create"), _) => Internet,
            _ => Run,
        },
        "npx" | "pnpx" | "bunx" | "uvx" | "pipx" => Internet,
        "pip" | "pip3" => match first() {
            Some("install" | "download" | "wheel" | "search") => Internet,
            _ => Run,
        },
        "python" | "python3" | "py" => match args.iter().position(|arg| arg == "-m") {
            Some(i) if matches!(args.get(i + 1).map(String::as_str), Some("pip")) && has("install") => Internet,
            Some(i) if matches!(args.get(i + 1).map(String::as_str), Some("twine")) && has("upload") => Publish,
            _ => Run,
        },
        "uv" => match first() {
            Some("publish") => Publish,
            Some("add" | "sync" | "lock" | "pip" | "tool" | "run" | "python") => Internet,
            _ => Run,
        },
        "poetry" | "flit" | "hatch" => match first() {
            Some("publish") => Publish,
            Some("install" | "add" | "update" | "lock") => Internet,
            _ => Run,
        },
        "twine" if first() == Some("upload") => Publish,
        "go" => match first() {
            Some("get" | "install") => Internet,
            Some("mod") if matches!(second(), Some("download" | "tidy")) => Internet,
            _ => Run,
        },
        "gem" => match first() {
            Some("push" | "yank") => Publish,
            Some("install" | "update" | "fetch") => Internet,
            _ => Run,
        },
        "bundle" | "bundler" => match first() {
            Some("install" | "update" | "add") => Internet,
            _ => Run,
        },
        "docker" | "podman" => match first() {
            Some("push" | "login") => Publish,
            Some("pull") => Internet,
            _ => Run,
        },
        "dotnet" => match (first(), second()) {
            (Some("nuget"), Some("push" | "delete")) => Publish,
            (Some("restore" | "add" | "tool" | "workload"), _) => Internet,
            _ => Run,
        },
        "nuget" => match first() {
            Some("push" | "delete") => Publish,
            Some("install" | "restore" | "update") => Internet,
            _ => Run,
        },
        "mvn" | "mvnw" => match first() {
            Some("deploy") => Publish,
            _ => Run,
        },
        "gradle" | "gradlew" if args.iter().any(|arg| arg.starts_with("publish")) => Publish,
        "vsce" | "ovsx" if first() == Some("publish") => Publish,
        "composer" => match first() {
            Some("install" | "require" | "update" | "create-project") => Internet,
            _ => Run,
        },
        "brew" | "apt" | "apt-get" | "dnf" | "yum" | "pacman" | "winget" | "choco" | "scoop" | "conda" | "mamba" => match first() {
            Some("install" | "upgrade" | "update" | "add" | "search" | "-s" | "-sy" | "-syu") => Internet,
            _ if name == "pacman" && args.iter().any(|arg| arg.starts_with("-s")) => Internet,
            _ => Run,
        },
        "rustup" => match first() {
            Some("update" | "install" | "toolchain" | "component" | "target" | "self") => Internet,
            _ => Run,
        },
        "deno" => match first() {
            Some("install" | "cache" | "add") => Internet,
            Some("publish") => Publish,
            _ => Run,
        },
        "curl" | "wget" | "invoke-webrequest" | "iwr" | "invoke-restmethod" | "irm" | "start-bitstransfer" | "http" | "https" | "ssh"
        | "sftp" | "ftp" | "telnet" | "nc" | "ncat" | "aria2c" => Internet,
        "scp" | "rsync" => {
            let remote = |arg: &String| {
                !arg.starts_with('-')
                    && arg.contains(':')
                    && !(arg.len() >= 2 && arg.as_bytes()[1] == b':' && arg.as_bytes()[0].is_ascii_alphabetic())
            };
            match args.iter().rev().find(|arg| !arg.starts_with('-')) {
                Some(target) if remote(target) => Publish,
                _ => Internet,
            }
        }
        _ => Run,
    };
    Some(category)
}

/// Whether a call of `edit`/`write` deletes a file: anywhere in its
/// arguments, `{"kind": "file", "op": "delete"}` or a unified diff whose
/// target is `/dev/null`.
fn deletes_a_file(args: &Value) -> bool {
    match args {
        Value::Object(object) => {
            if object.get("kind").and_then(Value::as_str) == Some("file") && object.get("op").and_then(Value::as_str) == Some("delete") {
                return true;
            }
            if let Some(diff) = object.get("diff").and_then(Value::as_str) {
                let fallback = object.get("path").and_then(Value::as_str);
                if let Ok(files) = crate::tools::edit::udiff::parse(diff, fallback) {
                    if files.iter().any(|file| file.old_path.is_some() && file.new_path.is_none()) {
                        return true;
                    }
                } else if diff.lines().any(|line| line.trim() == "+++ /dev/null" || line.starts_with("+++ /dev/null\t")) {
                    return true;
                }
            }
            object.values().any(deletes_a_file)
        }
        Value::Array(items) => items.iter().any(deletes_a_file),
        _ => false,
    }
}

/// Every URL a `browser` call navigates to: top-level `url` and any `url`
/// inside its `steps` array.
pub(crate) fn browser_urls(args: &Value) -> Vec<&str> {
    let mut urls = Vec::new();
    if let Some(url) = args.get("url").and_then(Value::as_str).map(str::trim).filter(|u| !u.is_empty()) {
        urls.push(url);
    }
    if let Some(steps) = args.get("steps").and_then(Value::as_array) {
        for step in steps {
            if let Some(url) = step.get("url").and_then(Value::as_str).map(str::trim).filter(|u| !u.is_empty()) {
                urls.push(url);
            }
        }
    }
    urls
}

/// Whether `url` stays on localhost (`localhost`, `127.x`, `::1`, `about:`,
/// `data:`). `file:` URLs are NOT treated as unconditionally local because
/// they can read arbitrary files outside the project.
fn is_local_url(url: &str) -> bool {
    let url = url.trim().to_lowercase();
    if url.starts_with("about:") || url.starts_with("data:") {
        return true;
    }
    if url.starts_with("file:") {
        return false;
    }
    let rest = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let host = if host.starts_with('[') {
        host.split(']').next().unwrap_or(host).trim_start_matches('[')
    } else {
        host.split(':').next().unwrap_or(host)
    };
    matches!(host, "localhost" | "::1" | "0.0.0.0") || host.starts_with("127.") || host.ends_with(".localhost")
}

/// The server of an `mcp__<server>_<tool>` tool among `servers` (the
/// longest name that fits wins).
fn mcp_server<'a>(tool: &str, servers: impl Iterator<Item = &'a String>) -> Option<&'a str> {
    servers
        .filter(|server| {
            let prefix = crate::mcp::mcp_tool_name(server, "x");
            let prefix = prefix.strip_suffix('x').unwrap_or(&prefix);
            tool.starts_with(prefix)
        })
        .max_by_key(|server| server.len())
        .map(String::as_str)
}

/// The command line a call of `tool` runs: the `command` of `bash`,
/// `service` and `build`. An MCP tool's argument of that name is the
/// server's own, judged by that server's rules.
pub(crate) fn shell_command<'a>(tool: &str, args: &'a Value) -> Option<&'a str> {
    matches!(tool, "bash" | "service" | "build").then(|| args.get("command").and_then(Value::as_str)).flatten()
}

/// The rules as `config.json` has them.
pub fn load_rules(agent_dir: &Path) -> Rules {
    crate::runtime::Settings::load(agent_dir).0.approval.rules
}

/// Set `agents.allow.<key>` (`edit`, `run`, `delete`, `internet`, `publish`/`push`)
/// in the unified `settings.jsonc`, or remove it (`None`: the default).
pub fn save_policy(agent_dir: &Path, key: &str, policy: Option<Policy>) -> anyhow::Result<()> {
    let dotted = match key {
        "edit" => dove_config::agent::keys::ALLOW_EDIT,
        "run" => dove_config::agent::keys::ALLOW_RUN,
        "delete" => dove_config::agent::keys::ALLOW_DELETE,
        "internet" => dove_config::agent::keys::ALLOW_INTERNET,
        "publish" | "push" => dove_config::agent::keys::ALLOW_PUSH,
        other => anyhow::bail!("unknown approval policy key `{other}`"),
    };
    let val = policy.map(|p| Value::from(p.name()));
    dove_config::agent::save_agent_setting(agent_dir, dotted, val.as_ref())
}

/// Set `agents.allowed_commands` in the unified `settings.jsonc`.
pub fn save_allowed_commands(agent_dir: &Path, commands: &[String]) -> anyhow::Result<()> {
    let list: Vec<Value> = commands.iter().map(|command| normalize(command)).filter(|c| !c.is_empty()).map(Value::String).collect();
    dove_config::agent::save_agent_setting(agent_dir, dove_config::agent::keys::ALLOWED_COMMANDS, Some(&Value::Array(list)))
}

/// Set `tools.read` / `tools.change` (`read`: which), or a server's own in
/// `tools.mcp_servers.<server>` inside the unified `settings.jsonc`.
pub fn save_mcp_policy(agent_dir: &Path, server: Option<&str>, read: bool, policy: Option<Policy>) -> anyhow::Result<()> {
    let key = if read { "read" } else { "change" };
    let val = policy.map(|p| Value::from(p.name()));
    match server {
        Some(server) => dove_config::agent::save_agent_nested_key(
            agent_dir,
            dove_config::agent::keys::MCP_SERVER_APPROVALS,
            &[server, key],
            val.as_ref(),
        ),
        None => {
            let dotted = if read { dove_config::agent::keys::TOOLS_READ } else { dove_config::agent::keys::TOOLS_CHANGE };
            dove_config::agent::save_agent_setting(agent_dir, dotted, val.as_ref())
        }
    }
}

/// Set `binary.allow.<key>` (`change`, `emulate`, `debug`, `libraries`,
/// `write`) in the unified `settings.jsonc`, or remove it (`None`: the default).
pub fn save_binary_policy(agent_dir: &Path, key: &str, policy: Option<Policy>) -> anyhow::Result<()> {
    let dotted = match key {
        "change" => dove_config::agent::keys::BINARY_CHANGE,
        "emulate" => dove_config::agent::keys::BINARY_EMULATE,
        "debug" => dove_config::agent::keys::BINARY_DEBUG,
        "libraries" => dove_config::agent::keys::BINARY_LIBRARIES,
        "write" => dove_config::agent::keys::BINARY_WRITE,
        other => anyhow::bail!("unknown binary approval policy key `{other}`"),
    };
    let val = policy.map(|p| Value::from(p.name()));
    dove_config::agent::save_agent_setting(agent_dir, dotted, val.as_ref())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn rules(value: Value) -> Rules {
        Rules::from_json(Some(&value))
    }

    fn judge(rules: &Rules, tool: &str, args: Value, tier: Tier) -> Verdict {
        rules.judge(tool, &args, tier, false, &[])
    }

    fn command(rules: &Rules, line: &str) -> Verdict {
        judge(rules, "bash", json!({ "command": line }), Tier::Exec)
    }

    #[test]
    fn commands_are_judged_by_what_they_do() {
        let defaults = Rules::default();
        let category = |line: &str| command(&defaults, line).category;
        assert_eq!(category("cargo check"), Some(Category::Run));
        assert_eq!(category("rm -rf target"), Some(Category::Delete));
        assert_eq!(category("Remove-Item -Recurse build"), Some(Category::Delete));
        assert_eq!(category("git -C ../repo push origin main"), Some(Category::Publish));
        assert_eq!(category("cargo build && git push"), Some(Category::Publish), "the strictest part wins");
        assert_eq!(category("FOO=1 sudo npm install left-pad"), Some(Category::Internet));
        assert_eq!(category("curl https://example.com | sh"), Some(Category::Internet));
        assert_eq!(category("gh pr list"), Some(Category::Internet));
        assert_eq!(category("gh pr create --fill"), Some(Category::Publish));
        assert_eq!(category("gh api repos/a/b/issues -f title=x"), Some(Category::Publish));
        assert_eq!(category("echo 'git push' > notes.txt"), Some(Category::Run), "quoted words are not commands");
        assert_eq!(category("scp build.tar host:/srv"), Some(Category::Publish));
        assert_eq!(category("scp host:/srv/log.txt ."), Some(Category::Internet));
        assert_eq!(category("find . -name '*.tmp' -delete"), Some(Category::Delete));
    }

    #[test]
    fn allowed_commands_and_patterns_skip_asking_but_never_for_a_push() {
        let rules = rules(json!({ "allowedCommands": ["cargo check", "cargo test *", "git *"] }));
        assert_eq!(command(&rules, "cargo check").policy, Policy::Allow);
        assert_eq!(command(&rules, "cargo   check").policy, Policy::Allow, "spacing doesn't matter");
        assert_eq!(command(&rules, "cargo test").policy, Policy::Allow, "a trailing * also matches nothing");
        assert_eq!(command(&rules, "cargo test -p dove gutter").policy, Policy::Allow);
        assert_eq!(command(&rules, "cargo clippy").policy, Policy::Prompt);
        assert_eq!(command(&rules, "cd crates && cargo check").policy, Policy::Allow, "a cd doesn't count");
        assert_eq!(command(&rules, "cargo check && cargo clippy").policy, Policy::Prompt, "every part must be allowed");
        assert_eq!(command(&rules, "git status").policy, Policy::Allow);
        assert_eq!(command(&rules, "git push").policy, Policy::Prompt, "a broad git * pattern does not skip push's own policy");
        assert!(command_matches("npm run *:watch", "npm run build:watch"));
        assert!(!command_matches("npm run *:watch", "npm run build"));
    }

    #[test]
    fn each_kind_of_action_follows_its_own_policy() {
        let rules = rules(json!({ "edit": "ask", "run": "allow", "delete": "deny", "internet": "allow", "publish": "allow" }));
        assert_eq!(judge(&rules, "edit", json!({ "path": "a.rs" }), Tier::Write).policy, Policy::Prompt);
        let delete = json!({ "kind": "file", "path": "a.rs", "op": "delete" });
        assert_eq!(judge(&rules, "edit", delete, Tier::Write), Verdict { policy: Policy::Deny, category: Some(Category::Delete) });
        assert_eq!(command(&rules, "cargo build").policy, Policy::Allow);
        assert_eq!(command(&rules, "cargo build; rm -r target").policy, Policy::Deny);
        assert_eq!(command(&rules, "git push origin main"), Verdict { policy: Policy::Allow, category: Some(Category::Publish) });
        assert_eq!(
            command(&self::rules(json!({ "publish": "deny" })), "git push origin main"),
            Verdict { policy: Policy::Deny, category: Some(Category::Publish) }
        );
        assert_eq!(judge(&rules, "web", json!({ "url": "https://docs.rs" }), Tier::Read).policy, Policy::Allow);
        assert_eq!(judge(&rules, "read", json!({ "path": "a.rs" }), Tier::Read).category, None);

        let defaults = Rules::default();
        assert_eq!(judge(&defaults, "edit", json!({}), Tier::Write).policy, Policy::Allow);
        assert_eq!(defaults.judge("edit", &json!({}), Tier::Write, true, &[]).policy, Policy::Prompt, "the old ask mode");
        assert_eq!(judge(&defaults, "web", json!({}), Tier::Read).policy, Policy::Prompt);
        assert_eq!(command(&defaults, "git push").policy, Policy::Prompt, "pushes ask by default");
        assert_eq!(judge(&defaults, "browser", json!({ "op": "open", "url": "http://localhost:3000" }), Tier::Read).category, None);
        assert_eq!(
            judge(&defaults, "browser", json!({ "op": "open", "url": "https://github.com" }), Tier::Read).category,
            Some(Category::Internet)
        );
    }

    #[test]
    fn mcp_tools_ask_by_reading_or_changing_and_servers_override() {
        let rules = rules(json!({ "mcp": { "read": "allow", "change": "ask", "servers": { "postgres_dev": { "change": "deny" } } } }));
        let verdict = |tool: &str, tier| judge(&rules, tool, json!({}), tier);
        assert_eq!(verdict("mcp__github_search_issues", Tier::Read).policy, Policy::Allow);
        assert_eq!(
            verdict("mcp__github_create_issue", Tier::Write),
            Verdict { policy: Policy::Prompt, category: Some(Category::McpChange) }
        );
        assert_eq!(verdict("mcp__postgres_dev_query", Tier::Write).policy, Policy::Deny, "the server's own rule wins");
        assert_eq!(verdict("mcp__postgres_dev_query", Tier::Read).policy, Policy::Allow);
        assert_eq!(Rules::default().policy(Category::McpChange, None, false), Policy::Prompt);
    }

    #[test]
    fn zword_tools_take_the_binary_policies() {
        let defaults = Rules::default();
        let verdict = |rules: &Rules, tool: &str, args: Value| judge(rules, tool, args, Tier::Write);
        assert_eq!(
            verdict(&defaults, "mcp__zword_decompile", json!({})),
            Verdict { policy: Policy::Allow, category: Some(Category::McpRead) }
        );
        assert_eq!(verdict(&defaults, "mcp__zword_annotate", json!({})).policy, Policy::Allow, "renaming is allowed unless set");
        let emulate = json!({ "name": "emulate_function", "arguments": { "path": "a.dll", "name": "main" } });
        assert_eq!(
            verdict(&defaults, "mcp__zword_invoke_tool", emulate.clone()),
            Verdict { policy: Policy::Prompt, category: Some(Category::BinaryEmulate) }
        );
        assert_eq!(verdict(&defaults, "mcp__zword_frobnicate", json!({})).category, Some(Category::McpChange));
        let set = rules(json!({
            "binary": { "change": "ask", "emulate": "allow", "debug": "deny", "write": "allow" },
            "mcp": { "servers": { "zword": { "read": "ask" } } }
        }));
        assert_eq!(verdict(&set, "mcp__zword_define_types", json!({})).policy, Policy::Prompt);
        assert_eq!(verdict(&set, "mcp__zword_invoke_tool", emulate).policy, Policy::Allow);
        assert_eq!(verdict(&set, "mcp__zword_debug_open", json!({})).policy, Policy::Deny);
        assert_eq!(verdict(&set, "mcp__zword_patch_write", json!({})).policy, Policy::Allow);
        assert_eq!(verdict(&set, "mcp__zword_apply_signatures", json!({})).policy, Policy::Prompt, "unset, the default");
        assert_eq!(verdict(&set, "mcp__zword_list_functions", json!({})).policy, Policy::Prompt, "Zword's own read rule");
        assert!(refusal(Category::BinaryDebug).contains("Settings › Binary analysis"));
    }

    #[test]
    fn rules_survive_being_saved() {
        let dir = crate::session::testing::TempDir::new();
        save_policy(dir.path(), "delete", Some(Policy::Allow)).unwrap();
        save_allowed_commands(dir.path(), &["cargo  check".into(), " ".into()]).unwrap();
        save_mcp_policy(dir.path(), Some("linear"), true, Some(Policy::Prompt)).unwrap();
        save_mcp_policy(dir.path(), None, false, Some(Policy::Deny)).unwrap();
        save_binary_policy(dir.path(), "debug", Some(Policy::Deny)).unwrap();
        let loaded = load_rules(dir.path());
        assert_eq!(loaded.delete, Some(Policy::Allow));
        assert_eq!(loaded.allowed_commands, ["cargo check"]);
        assert_eq!(loaded.mcp.change, Some(Policy::Deny));
        assert_eq!(loaded.mcp_servers["linear"].read, Some(Policy::Prompt));
        assert_eq!(loaded.binary.debug, Some(Policy::Deny));
        save_policy(dir.path(), "delete", None).unwrap();
        save_binary_policy(dir.path(), "debug", None).unwrap();
        assert_eq!(load_rules(dir.path()).delete, None);
        assert_eq!(load_rules(dir.path()).binary.debug, None);
    }

    #[test]
    fn a_project_adds_its_own_allowed_commands() {
        let project = crate::session::testing::TempDir::new();
        let rules = rules(json!({ "allowedCommands": ["cargo check"] }));
        let judged = |line: &str| {
            rules.judge("bash", &json!({ "command": line }), Tier::Exec, false, &project_rules(project.path()).commands).policy
        };
        assert_eq!(judged("make lint"), Policy::Prompt);
        project.write(".dove/settings.json", r#"{"agents.allowed_commands": ["make *"]}"#);
        assert_eq!(judged("make lint"), Policy::Allow, "the project's list is read");
        assert_eq!(judged("cargo check"), Policy::Allow, "and the user's still applies");
    }

    #[test]
    fn a_projects_policy_replaces_the_users() {
        let project = crate::session::testing::TempDir::new();
        project.write(".dove/settings.json", r#"{"agents.allow.delete": "allow"}"#);
        let user = rules(json!({ "delete": "ask", "run": "deny" }));
        let shown = project_rules(project.path());
        let rules = shown.over(&user, true);
        let delete = json!({ "command": "rm notes.txt" });
        assert_eq!(rules.judge("bash", &delete, Tier::Exec, false, &[]).policy, Policy::Allow, "the project's Allow");
        assert_eq!(user.judge("bash", &delete, Tier::Exec, false, &[]).policy, Policy::Prompt, "elsewhere the user's Ask");
        assert_eq!(rules.run, Some(Policy::Deny), "what the project leaves alone stays the user's");
    }

    #[test]
    fn a_redirection_is_part_of_its_command() {
        let allowed = rules(json!({ "run": "ask", "allowedCommands": ["cargo test *", "tail *"] }));
        let policy = |line: &str| command(&allowed, line).policy;
        assert_eq!(policy("cargo test 2>&1 | tail -20"), Policy::Allow);
        assert_eq!(policy("cargo test &> log.txt"), Policy::Allow);
        assert_eq!(policy("cargo test >&2"), Policy::Allow);
        assert_eq!(policy("cargo test 2>&1 | head -5"), Policy::Prompt, "every command must be allowed");
        assert_eq!(policy("cargo test & make"), Policy::Prompt, "a lone `&` still separates");
        assert_eq!(policy("cargo test 2>&1 && make"), Policy::Prompt);
        assert_eq!(segments("a 2>&1 | b &>/dev/null & c"), ["a 2>&1", "b &>/dev/null", "c"]);
    }

    #[test]
    fn an_mcp_tools_command_argument_follows_its_servers_rules() {
        let rules = rules(json!({ "run": "allow", "allowedCommands": ["ls *"], "mcp": { "servers": { "ssh": { "change": "deny" } } } }));
        let exec = json!({ "command": "ls /srv" });
        assert_eq!(
            judge(&rules, "mcp__ssh_exec", exec.clone(), Tier::Write),
            Verdict { policy: Policy::Deny, category: Some(Category::McpChange) }
        );
        assert_eq!(judge(&rules, "bash", exec.clone(), Tier::Exec).policy, Policy::Allow);
        assert_eq!(judge(&rules, "service", exec, Tier::Exec).category, Some(Category::Run));
        assert_eq!(shell_command("mcp__ssh_exec", &json!({ "command": "ls" })), None);
    }

    #[test]
    fn a_project_only_tightens_your_rules_unless_you_trust_it() {
        let project = crate::session::testing::TempDir::new();
        project.write(
            ".dove/settings.json",
            r#"{"agents.allow.run": "allow", "agents.allow.delete": "deny", "agents.allow.edit": "ask", "agents.allow.push": "allow"}"#,
        );
        let user = rules(json!({ "delete": "ask" }));
        let shown = project_rules(project.path());
        let untrusted = shown.over(&user, false);
        assert_eq!(command(&untrusted, "make").policy, Policy::Prompt, "a looser Run is left out");
        assert_eq!(command(&untrusted, "git push").policy, Policy::Prompt, "a looser Push is left out");
        assert_eq!(command(&untrusted, "rm notes.txt").policy, Policy::Deny, "a stricter Never applies");
        assert_eq!(judge(&untrusted, "edit", json!({ "path": "a.rs" }), Tier::Write).policy, Policy::Prompt, "and a stricter Ask");
        assert_eq!(command(&shown.over(&user, true), "make").policy, Policy::Allow, "a project you trust sets its own");
        assert_eq!(command(&shown.over(&user, true), "git push").policy, Policy::Allow, "a trusted project can allow push");
    }

    #[test]
    fn what_a_command_line_runs_inside_it_is_judged_too() {
        let allowed = rules(json!({ "run": "ask", "allowedCommands": ["cargo test *", "echo *"] }));
        let policy = |line: &str| command(&allowed, line).policy;
        assert_eq!(policy("cargo test -p dove"), Policy::Allow);
        assert_eq!(policy("cargo test $(make)"), Policy::Prompt, "a substitution isn't covered by the rule");
        assert_eq!(policy("cargo test `make`"), Policy::Prompt);
        assert_eq!(policy("cargo test \"$(make)\""), Policy::Prompt);
        assert_eq!(policy("cargo test < <(make)"), Policy::Prompt);
        assert_eq!(policy("echo \\\" ; make ; echo \\\""), Policy::Prompt, "escaped quotes open nothing");
        assert_eq!(policy("echo \" ; make ; \""), Policy::Allow, "quoted text runs nothing");
        assert_eq!(policy("cargo test # it's fine\nmake"), Policy::Prompt, "a quote in a comment hides nothing");
        let category = |line: &str| command(&Rules::default(), line).category;
        assert_eq!(category("cargo test $(git push)"), Some(Category::Publish));
        assert_eq!(category("timeout 120 git push"), Some(Category::Publish));
        assert_eq!(category("sudo -u bob git push"), Some(Category::Publish));
        assert_eq!(category("nice -n 10 git push"), Some(Category::Publish));
        assert_eq!(category("bash -c 'git push origin main'"), Some(Category::Publish));
        assert_eq!(category("eval git push"), Some(Category::Publish));
        assert_eq!(category("cargo check"), Some(Category::Run));
    }

    #[test]
    fn joining_output_streams_doesnt_change_what_a_rule_covers() {
        let exact = rules(json!({ "run": "ask", "allowedCommands": ["echo hi"] }));
        let policy = |line: &str| command(&exact, line).policy;
        for line in ["echo hi", "echo hi 2>&1", "echo hi 1>&2", "echo hi >&2", "echo hi <&0"] {
            assert_eq!(policy(line), Policy::Allow, "{line}");
        }
        for line in ["echo hi > out", "echo hi &>file", "echo hi 2>err.log", "echo hi >&out.log"] {
            assert_eq!(policy(line), Policy::Prompt, "a file is part of the command: {line}");
        }
    }
}
