//! A guard as its source describes it, and the guard file format: the
//! frontmatter (`condition`, `astCondition`, `scope`, `globs`,
//! `interruptMode`, `description`, `question`, `agents`, `enabled`, `kind`,
//! `models`, `roles`, `nodes`, `ladder`, `repeat`, `detector`, `threshold`,
//! `judge`, `judgeModel`). The body is the message.

use std::path::PathBuf;

use dove_agent_model::{Detector, GuardId, GuardKind, GuardProblem, GuardResponse, GuardSource};
use serde_yaml_ng::Value as Yaml;

/// A guard, from a pack, a file or a flow.
#[derive(Clone, Debug, PartialEq)]
pub struct Guard {
    pub id: GuardId,
    pub name: String,
    pub description: String,
    pub kind: GuardKind,
    pub source: GuardSource,
    /// On, with the user's settings applied.
    pub enabled: bool,
    /// On unless the user turns it off (`enabled: false` in a file).
    pub default_enabled: bool,
    /// What the agent is told when it fires.
    pub message: String,
    /// Regex conditions (any matches).
    pub condition: Vec<String>,
    /// ast-grep patterns, over what an `edit`/`write` introduces.
    pub ast_condition: Vec<String>,
    /// Stream scope tokens: `text`, `thinking`, `tool`, `tool:edit(*.rs)`.
    pub scope: Vec<String>,
    /// Paths a call must name for the guard to apply.
    pub globs: Vec<String>,
    pub interrupt_mode: InterruptMode,
    /// Model globs (`deepseek/*`, `*deepseek*`); empty: every model.
    pub models: Vec<String>,
    /// Agent globs (`main`, `worker`, a definition's name); empty: all.
    pub roles: Vec<String>,
    /// Flock flow node globs (`n5`, `swarm/*`); empty: all.
    pub nodes: Vec<String>,
    /// What each firing in a row does, lowest first; the last step repeats.
    pub ladder: Vec<GuardResponse>,
    pub repeat: Repeat,
    /// A behaviour guard's detector and how often it must see it.
    pub detector: Option<Detector>,
    pub threshold: u32,
    /// A judge guard's plain-language rule.
    pub judge: Option<String>,
    /// The judge's model selector; `None`: the `smol` role.
    pub judge_model: Option<String>,
}

/// `interruptMode`: which streams a rewind may cut. A match where it
/// may not is nudged instead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InterruptMode {
    #[default]
    Always,
    ProseOnly,
    ToolOnly,
    Never,
}

impl InterruptMode {
    fn parse(text: &str) -> Option<Self> {
        Some(match text.trim().to_ascii_lowercase().as_str() {
            "always" => Self::Always,
            "prose-only" | "prose" => Self::ProseOnly,
            "tool-only" | "tool" => Self::ToolOnly,
            "never" => Self::Never,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::ProseOnly => "prose-only",
            Self::ToolOnly => "tool-only",
            Self::Never => "never",
        }
    }
}

/// When a guard may fire again. Within one turn a guard that trips again
/// always climbs its ladder; this says what happens after that turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    /// Spent after the turn it fired in (`repeat: once`).
    Once,
    /// Fires again in later turns (behaviour guards restart their ladder each
    /// turn; pattern and judge guards carry their rung across turns).
    Turn,
    /// Fires again once this many steps passed since it last fired.
    Gap(u32),
}

impl Repeat {
    fn parse(value: &Yaml) -> Option<Self> {
        if let Some(steps) = value.as_u64() {
            return Some(Self::Gap(steps.min(u64::from(u32::MAX)) as u32));
        }
        let text = value.as_str()?.trim().to_ascii_lowercase();
        Some(match text.as_str() {
            "once" => Self::Once,
            "turn" | "per-turn" | "always" => Self::Turn,
            _ => {
                let steps = text.strip_prefix("gap:").or_else(|| text.strip_prefix("after-gap:"))?;
                Self::Gap(steps.trim().parse().ok()?)
            }
        })
    }

    pub fn label(self) -> String {
        match self {
            Self::Once => "once".into(),
            Self::Turn => "turn".into(),
            Self::Gap(steps) => format!("gap:{steps}"),
        }
    }
}

pub(crate) fn response_name(response: GuardResponse) -> &'static str {
    match response {
        GuardResponse::Nudge => "nudge",
        GuardResponse::Rewind => "rewind",
        GuardResponse::Pause => "pause",
    }
}

fn parse_response(text: &str) -> Option<GuardResponse> {
    Some(match text.trim().to_ascii_lowercase().as_str() {
        "nudge" | "warn" => GuardResponse::Nudge,
        "rewind" | "interrupt" => GuardResponse::Rewind,
        "pause" | "ask" | "escalate" => GuardResponse::Pause,
        _ => return None,
    })
}

pub(crate) fn detector_name(detector: Detector) -> &'static str {
    match detector {
        Detector::SameCall => "same_call",
        Detector::SameFailure => "same_failure",
        Detector::EditOscillation => "edit_oscillation",
        Detector::Reread => "reread",
        Detector::NoProgress => "no_progress",
        Detector::SpendVelocity => "spend_velocity",
        Detector::TestWeakening => "test_weakening",
        Detector::OutOfScope => "out_of_scope",
        Detector::ToolCallAsText => "tool_call_as_text",
        Detector::UnknownTool => "unknown_tool",
        Detector::DroppedPlan => "dropped_plan",
        Detector::TeamOverlap => "team_overlap",
    }
}

pub(crate) fn parse_detector(text: &str) -> Option<Detector> {
    let key = text.trim().to_ascii_lowercase().replace('-', "_");
    [
        Detector::SameCall,
        Detector::SameFailure,
        Detector::EditOscillation,
        Detector::Reread,
        Detector::NoProgress,
        Detector::SpendVelocity,
        Detector::TestWeakening,
        Detector::OutOfScope,
        Detector::ToolCallAsText,
        Detector::UnknownTool,
        Detector::DroppedPlan,
        Detector::TeamOverlap,
    ]
    .into_iter()
    .find(|detector| detector_name(*detector) == key)
}

/// The default threshold of a detector (how many sightings fire it).
pub(crate) fn default_threshold(detector: Detector) -> u32 {
    match detector {
        Detector::SameCall => 3,
        Detector::SameFailure => 2,
        Detector::EditOscillation => 2,
        Detector::Reread => 3,
        Detector::NoProgress => 10,
        // Percent of the pause level reached (behaviour.rs: a quarter of the
        // agent's budget in five minutes, at least $0.50, else $2 a minute).
        Detector::SpendVelocity => 100,
        Detector::TestWeakening | Detector::OutOfScope | Detector::ToolCallAsText | Detector::UnknownTool | Detector::TeamOverlap => 1,
        Detector::DroppedPlan => super::behaviour::PLAN_DRIFT_STEPS,
    }
}

/// `---` frontmatter and the body after it; no frontmatter: all body.
pub(crate) fn split_frontmatter(text: &str) -> Result<(Option<&str>, &str), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text.strip_prefix("---").filter(|rest| rest.starts_with('\n') || rest.starts_with("\r\n")) else {
        return Ok((None, text));
    };
    let rest = rest.trim_start_matches('\r').strip_prefix('\n').unwrap_or(rest);
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Ok((Some(&rest[..offset]), &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    Err("the frontmatter has no closing `---`".into())
}

/// A string or a list of strings (comma-separated strings split for the
/// list fields that take it), trimmed, empties dropped, deduplicated.
fn strings(value: Option<&Yaml>, split: bool) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |text: &str| {
        let parts: Vec<&str> = if split { split_tokens(text) } else { vec![text] };
        for part in parts {
            let part = part.trim();
            let part = strip_quotes(part);
            if !part.is_empty() && !out.iter().any(|seen| seen == part) {
                out.push(part.to_owned());
            }
        }
    };
    match value {
        None | Some(Yaml::Null) => {}
        Some(Yaml::String(text)) => push(text),
        Some(Yaml::Sequence(items)) => {
            for item in items {
                match item {
                    Yaml::String(text) => push(text),
                    Yaml::Number(number) => push(&number.to_string()),
                    other => return Err(format!("expected text, got {other:?}")),
                }
            }
        }
        Some(other) => return Err(format!("expected text or a list, got {other:?}")),
    }
    Ok(out)
}

fn strip_quotes(token: &str) -> &str {
    let bytes = token.as_bytes();
    if bytes.len() >= 2 && (bytes[0] == b'"' || bytes[0] == b'\'') && bytes[bytes.len() - 1] == bytes[0] {
        token[1..token.len() - 1].trim()
    } else {
        token
    }
}

/// Split at commas outside `()`, `[]`, `{}` and quotes:
/// `tool:edit(*.{rs,toml})` stays one token.
pub(crate) fn split_tokens(value: &str) -> Vec<&str> {
    let (mut tokens, mut depth, mut quote, mut start) = (Vec::new(), 0i32, None::<char>, 0);
    let mut previous = '\0';
    for (at, ch) in value.char_indices() {
        match quote {
            Some(open) => {
                if ch == open && previous != '\\' {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth = (depth - 1).max(0),
                ',' if depth == 0 => {
                    tokens.push(&value[start..at]);
                    start = at + 1;
                }
                _ => {}
            },
        }
        previous = ch;
    }
    tokens.push(&value[start..]);
    tokens.into_iter().map(str::trim).filter(|token| !token.is_empty()).collect()
}

/// A file glob: `*.rs`, `src/**/*.ts` — a condition that is a
/// path, not a regex.
fn is_file_glob(token: &str) -> bool {
    let token = token.trim();
    if token.is_empty() || token.contains(['\\', '^', '$', '+', '|', '(', ')']) {
        return false;
    }
    if !token.contains(['?', '*', '[', ']', '{', '}']) {
        return false;
    }
    if token.contains('/') {
        return true;
    }
    token.strip_prefix("*.").is_some_and(|ext| !ext.is_empty() && !ext.contains(char::is_whitespace) && !ext.contains('/'))
}

/// Parse a guard file's text. `id`: its file stem (or a flow guard's name).
pub fn parse_guard(id: &str, text: &str, source: GuardSource) -> Result<Guard, String> {
    let (front, body) = split_frontmatter(text)?;
    let front: Yaml = match front {
        Some(front) if !front.trim().is_empty() => {
            serde_yaml_ng::from_str(front).map_err(|error| format!("the frontmatter isn't valid YAML: {error}"))?
        }
        _ => Yaml::Mapping(Default::default()),
    };
    if !front.is_mapping() {
        return Err("the frontmatter must be a mapping of fields".into());
    }
    let get = |key: &str| front.get(key);
    let field = |key: &str, split: bool| strings(get(key), split).map_err(|error| format!("`{key}`: {error}"));
    let text_field = |key: &str| -> Result<Option<String>, String> {
        match get(key) {
            None | Some(Yaml::Null) => Ok(None),
            Some(Yaml::String(text)) => Ok(Some(text.trim().to_owned()).filter(|text| !text.is_empty())),
            Some(Yaml::Bool(value)) => Ok(Some(value.to_string())),
            Some(Yaml::Number(value)) => Ok(Some(value.to_string())),
            Some(other) => Err(format!("`{key}`: expected text, got {other:?}")),
        }
    };
    // A condition that is a file glob scopes `edit`/`write` to it instead.
    let raw_condition = field("condition", false)?;
    let mut scope = field("scope", true)?;
    let mut condition = Vec::new();
    let mut inferred = false;
    for token in raw_condition {
        if is_file_glob(&token) {
            for tool in ["edit", "write"] {
                let scoped = format!("tool:{tool}({token})");
                if !scope.contains(&scoped) {
                    scope.push(scoped);
                }
            }
            inferred = true;
        } else {
            condition.push(token);
        }
    }
    if condition.is_empty() && inferred {
        condition.push(".*".into());
    }
    let ast_condition = field("astCondition", false)?;
    let judge = match text_field("judge")? {
        Some(rule) => Some(rule),
        None => text_field("question")?,
    };
    let detector = match text_field("detector")? {
        Some(name) => Some(parse_detector(&name).ok_or_else(|| format!("`detector`: unknown detector `{name}`"))?),
        None => None,
    };
    let kind = match text_field("kind")? {
        Some(kind) => match kind.to_ascii_lowercase().as_str() {
            "pattern" => GuardKind::Pattern,
            "behaviour" | "behavior" => GuardKind::Behaviour,
            "judge" => GuardKind::Judge,
            other => return Err(format!("`kind`: expected pattern, behaviour or judge, got `{other}`")),
        },
        None if judge.is_some() => GuardKind::Judge,
        None if detector.is_some() => GuardKind::Behaviour,
        None => GuardKind::Pattern,
    };
    match kind {
        GuardKind::Pattern if condition.is_empty() && ast_condition.is_empty() => {
            return Err("a pattern guard needs a `condition` or an `astCondition`".into());
        }
        GuardKind::Behaviour if detector.is_none() => return Err("a behaviour guard needs a `detector`".into()),
        GuardKind::Judge if judge.is_none() => return Err("a judge guard needs a `judge` rule".into()),
        // The judge costs a request: only calls the cheap filters let through.
        GuardKind::Judge if condition.is_empty() && ast_condition.is_empty() && scope.is_empty() => {
            return Err("a judge guard needs a pre-filter: a `condition`, or a `scope` naming the tools it checks".into());
        }
        _ => {}
    }
    let interrupt_mode = match text_field("interruptMode")? {
        Some(mode) => InterruptMode::parse(&mode)
            .ok_or_else(|| format!("`interruptMode`: expected always, prose-only, tool-only or never, got `{mode}`"))?,
        None => InterruptMode::Always,
    };
    let ladder = match get("ladder") {
        None | Some(Yaml::Null) => default_ladder(kind),
        Some(value) => {
            // Steps may repeat (`nudge, nudge, pause`): not deduplicated.
            let steps: Vec<String> = match value {
                Yaml::String(text) => split_tokens(text).into_iter().map(str::to_owned).collect(),
                Yaml::Sequence(items) => items.iter().map(|item| item.as_str().unwrap_or_default().trim().to_owned()).collect(),
                other => return Err(format!("`ladder`: expected a list of steps, got {other:?}")),
            };
            let mut ladder = Vec::with_capacity(steps.len());
            for step in steps {
                ladder.push(parse_response(&step).ok_or_else(|| format!("`ladder`: unknown step `{step}` (nudge, rewind, pause)"))?);
            }
            if ladder.is_empty() {
                return Err("`ladder` is empty".into());
            }
            ladder
        }
    };
    let repeat = match get("repeat") {
        None | Some(Yaml::Null) => Repeat::Turn,
        Some(value) => Repeat::parse(value).ok_or_else(|| format!("`repeat`: expected once, turn or gap:N, got {value:?}"))?,
    };
    let threshold = match get("threshold") {
        None | Some(Yaml::Null) => detector.map_or(1, default_threshold),
        Some(value) => value
            .as_u64()
            .filter(|n| *n >= 1)
            .map(|n| n.min(u64::from(u32::MAX)) as u32)
            .ok_or_else(|| format!("`threshold`: expected a whole number of at least 1, got {value:?}"))?,
    };
    let default_enabled = match get("enabled") {
        None | Some(Yaml::Null) => true,
        Some(Yaml::Bool(on)) => *on,
        Some(other) => return Err(format!("`enabled`: expected true or false, got {other:?}")),
    };
    let mut roles = field("roles", true)?;
    for agent in field("agents", true)? {
        let agent = agent.to_lowercase();
        if !roles.contains(&agent) {
            roles.push(agent);
        }
    }
    let name = text_field("name")?.unwrap_or_else(|| id.to_owned());
    let guard = Guard {
        id: id.into(),
        name,
        description: text_field("description")?.unwrap_or_default(),
        kind,
        source,
        enabled: default_enabled,
        default_enabled,
        message: body.trim().to_owned(),
        condition,
        ast_condition,
        scope,
        globs: field("globs", true)?,
        interrupt_mode,
        models: field("models", true)?,
        roles,
        nodes: field("nodes", true)?,
        ladder,
        repeat,
        detector,
        threshold,
        judge,
        judge_model: text_field("judgeModel")?,
    };
    if guard.message.is_empty() && guard.kind != GuardKind::Behaviour {
        return Err("the guard has no message (the text after the frontmatter)".into());
    }
    Ok(guard)
}

/// The ladder of a guard that names none.
pub(crate) fn default_ladder(kind: GuardKind) -> Vec<GuardResponse> {
    match kind {
        GuardKind::Pattern | GuardKind::Judge => vec![GuardResponse::Rewind, GuardResponse::Pause],
        GuardKind::Behaviour => vec![GuardResponse::Nudge, GuardResponse::Pause],
    }
}

/// A guard file's text for `guard` (what [`parse_guard`] reads back).
pub fn guard_file_text(guard: &Guard) -> String {
    fn list(out: &mut String, key: &str, items: &[String]) {
        if items.is_empty() {
            return;
        }
        out.push_str(key);
        out.push_str(":\n");
        for item in items {
            out.push_str("  - ");
            out.push_str(&yaml_string(item));
            out.push('\n');
        }
    }
    let mut out = String::from("---\n");
    if guard.name != *guard.id {
        out.push_str(&format!("name: {}\n", yaml_string(&guard.name)));
    }
    if !guard.description.is_empty() {
        out.push_str(&format!("description: {}\n", yaml_string(&guard.description)));
    }
    let kind = match guard.kind {
        GuardKind::Pattern => "pattern",
        GuardKind::Behaviour => "behaviour",
        GuardKind::Judge => "judge",
    };
    out.push_str(&format!("kind: {kind}\n"));
    list(&mut out, "condition", &guard.condition);
    list(&mut out, "astCondition", &guard.ast_condition);
    list(&mut out, "scope", &guard.scope);
    list(&mut out, "globs", &guard.globs);
    if guard.interrupt_mode != InterruptMode::Always {
        out.push_str(&format!("interruptMode: {}\n", guard.interrupt_mode.as_str()));
    }
    list(&mut out, "models", &guard.models);
    list(&mut out, "roles", &guard.roles);
    list(&mut out, "nodes", &guard.nodes);
    let ladder: Vec<&str> = guard.ladder.iter().map(|step| response_name(*step)).collect();
    out.push_str(&format!("ladder: [{}]\n", ladder.join(", ")));
    out.push_str(&format!("repeat: {}\n", yaml_string(&guard.repeat.label())));
    if let Some(detector) = guard.detector {
        out.push_str(&format!("detector: {}\n", detector_name(detector)));
        out.push_str(&format!("threshold: {}\n", guard.threshold));
    }
    if let Some(judge) = &guard.judge {
        out.push_str(&format!("judge: {}\n", yaml_string(judge)));
    }
    if let Some(model) = &guard.judge_model {
        out.push_str(&format!("judgeModel: {}\n", yaml_string(model)));
    }
    if !guard.default_enabled {
        out.push_str("enabled: false\n");
    }
    out.push_str("---\n");
    out.push_str(guard.message.trim());
    out.push('\n');
    out
}

fn yaml_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| format!("{text:?}"))
}

/// A problem with a guard source.
pub(crate) fn problem(path: Option<PathBuf>, guard: Option<&str>, error: impl Into<String>) -> GuardProblem {
    GuardProblem { path, guard: guard.map(Into::into), error: error.into() }
}
