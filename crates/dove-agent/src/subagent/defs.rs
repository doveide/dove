//! Agent definitions: markdown with frontmatter, project > user > bundled.
//!
//! Flock bundles three: `worker` (implements; role `worker`), `runner`
//! (read-only lookups; role `runner`) and `reviewer` (judges a change;
//! role `reviewer`).

use std::{
    fs,
    path::{Path, PathBuf},
};

use dove_llm::{Effort, Json};
use serde_json::{Map, Value};

const BUNDLED: [(&str, &str); 3] = [
    ("worker.md", include_str!("agents/worker.md")),
    ("runner.md", include_str!("agents/runner.md")),
    ("reviewer.md", include_str!("agents/reviewer.md")),
];

/// The definition dove ships for the agent `name` (`worker`, `runner`,
/// `reviewer`), as its file reads: what Settings › Agents copies into the
/// user's own `agents/<name>.md` to edit it.
pub fn bundled_definition(name: &str) -> Option<&'static str> {
    BUNDLED.iter().find(|(file, _)| file.strip_suffix(".md") == Some(name)).map(|(_, text)| *text)
}

/// The definition a `task` item without `agent` runs.
pub const DEFAULT_AGENT: &str = "worker";

#[derive(Clone, Debug, PartialEq)]
pub struct AgentDef {
    pub name: String,
    pub description: String,
    /// Tool names; `None` is every tool.
    pub tools: Option<Vec<String>>,
    /// The role whose model it runs on (`lead`, `worker`, `runner`,
    /// `reviewer`), unless `model` names one.
    pub role: Option<String>,
    /// Explicit model selectors in order of preference.
    pub model: Vec<String>,
    pub thinking: Option<Effort>,
    /// JSON Schema of the yielded data.
    pub output: Option<Json>,
    /// Gets the session's MCP tools (frontmatter `mcp: false` drops them).
    pub mcp: bool,
    /// Runs in its own copy of the project (frontmatter `isolated: true`).
    pub isolated: bool,
    pub system_prompt: String,
}

/// `.flock/agents` (the nearest one walking up from `cwd`, below the home
/// directory), then `agent_dir/agents`, then bundled; first by name wins.
pub fn discover_agents(cwd: &Path, agent_dir: &Path) -> Vec<AgentDef> {
    let mut agents: Vec<AgentDef> = Vec::new();
    let mut add = |def: AgentDef| {
        if !agents.iter().any(|known| known.name == def.name) {
            agents.push(def);
        }
    };
    let home = crate::runtime::home_dir();
    let project = cwd
        .ancestors()
        .take_while(|dir| home.as_deref() != Some(*dir))
        .map(|dir| dir.join(".flock").join("agents"))
        .find(|dir| dir.is_dir());
    for dir in project.into_iter().chain([agent_dir.join("agents")]) {
        for path in markdown_files(&dir) {
            match fs::read_to_string(&path) {
                Ok(text) => match parse_agent(&text) {
                    Some(def) => add(def),
                    None => log::warn!("agent definition {} has no name or description", path.display()),
                },
                Err(error) => log::warn!("can't read agent definition {}: {error}", path.display()),
            }
        }
    }
    for (file, text) in BUNDLED {
        add(parse_agent(text).unwrap_or_else(|| panic!("bundled agent {file} is malformed")));
    }
    agents
}

fn markdown_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")))
        .collect();
    files.sort();
    files
}

/// `---` frontmatter (`name`, `description` required; `tools`, `role`,
/// `model`, `thinking`, `mcp`, `isolated`, `output`), then the system prompt.
pub fn parse_agent(text: &str) -> Option<AgentDef> {
    let (front, body) = split_frontmatter(text)?;
    let front = parse_yaml(front);
    let field = |key: &str| front.get(key).filter(|value| !value.is_null());
    let string = |key: &str| field(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let name = string("name")?.to_owned();
    let description = string("description")?.to_owned();
    // Definitions written before a tool's rename keep working.
    let tools = field("tools").map(string_list).map(|tools| tools.iter().map(|tool| crate::tools::current_name(tool).to_owned()).collect());
    let model = field("model").map(string_list).unwrap_or_default();
    let role = string("role").map(|role| role.trim_start_matches('@').to_owned());
    let thinking = string("thinking").and_then(|level| serde_json::from_value::<Effort>(Value::String(level.to_lowercase())).ok());
    let output = field("output").cloned().map(crate::tools::yield_::normalize_schema);
    let mcp = field("mcp").and_then(Value::as_bool).unwrap_or(true);
    let isolated = field("isolated").and_then(Value::as_bool).unwrap_or(false);
    Some(AgentDef { name, description, tools, role, model, thinking, output, mcp, isolated, system_prompt: body.trim().to_owned() })
}

/// A CSV string or a list.
fn string_list(value: &Value) -> Vec<String> {
    let items: Vec<String> = match value {
        Value::Array(items) => items.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        Value::String(text) => text.split(',').map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    items.into_iter().map(|item| item.trim().to_owned()).filter(|item| !item.is_empty()).collect()
}

fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rest = text.strip_prefix("---")?;
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n'))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

/// The YAML subset agent frontmatter uses: block mappings and sequences by
/// indentation, `[a, b]` flow lists, quoted and plain scalars, `|`/`>`
/// block scalars and `#` comments.
fn parse_yaml(text: &str) -> Map<String, Value> {
    let lines: Vec<(usize, &str)> = text
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        })
        .map(|line| (line.len() - line.trim_start().len(), line.trim_end()))
        .collect();
    let mut index = 0;
    match block(&lines, &mut index, 0) {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn block(lines: &[(usize, &str)], index: &mut usize, indent: usize) -> Value {
    let Some(&(first, line)) = lines.get(*index) else { return Value::Null };
    if first < indent {
        return Value::Null;
    }
    let indent = first;
    if line.trim_start().starts_with("- ") || line.trim_start() == "-" {
        let mut items = Vec::new();
        while let Some(&(at, line)) = lines.get(*index) {
            let item = line.trim_start();
            if at != indent || !(item.starts_with("- ") || item == "-") {
                break;
            }
            *index += 1;
            let rest = item[1..].trim();
            items.push(if rest.is_empty() { block(lines, index, indent + 1) } else { scalar(rest) });
        }
        return Value::Array(items);
    }
    let mut map = Map::new();
    while let Some(&(at, line)) = lines.get(*index) {
        if at != indent {
            break;
        }
        let entry = line.trim_start();
        let Some((key, value)) = entry.split_once(':').filter(|(_, value)| value.is_empty() || value.starts_with(' ')) else {
            break;
        };
        *index += 1;
        let key = unquote(key.trim()).to_owned();
        let value = value.trim();
        let value = match value {
            "" => block(lines, index, indent + 1),
            "|" | "|-" | ">" | ">-" => block_scalar(lines, index, indent, value.starts_with('>')),
            _ => scalar(value),
        };
        map.insert(key, value);
    }
    Value::Object(map)
}

fn block_scalar(lines: &[(usize, &str)], index: &mut usize, indent: usize, folded: bool) -> Value {
    let mut parts = Vec::new();
    let mut inner = None;
    while let Some(&(at, line)) = lines.get(*index) {
        if at <= indent {
            break;
        }
        let inner = *inner.get_or_insert(at);
        parts.push(&line[inner.min(at)..]);
        *index += 1;
    }
    Value::String(parts.join(if folded { " " } else { "\n" }))
}

fn scalar(text: &str) -> Value {
    let text = strip_comment(text);
    if let Some(inner) = text.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        return Value::Array(inner.split(',').map(str::trim).filter(|item| !item.is_empty()).map(scalar).collect());
    }
    if text.starts_with('"') || text.starts_with('\'') {
        return Value::String(unquote(text).replace("\\\"", "\""));
    }
    match text {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "null" | "~" => Value::Null,
        _ => text
            .parse::<i64>()
            .map(Value::from)
            .or_else(|_| text.parse::<f64>().map(Value::from))
            .unwrap_or_else(|_| Value::String(text.to_owned())),
    }
}

/// A plain scalar ends at ` #`.
fn strip_comment(text: &str) -> &str {
    if text.starts_with('"') || text.starts_with('\'') {
        return text;
    }
    text.find(" #").map_or(text, |at| text[..at].trim_end())
}

fn unquote(text: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = text.strip_prefix(quote).and_then(|rest| rest.strip_suffix(quote)) {
            return inner;
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    #[test]
    fn bundled_worker_runner_and_reviewer_parse() {
        let dir = std::env::temp_dir().join(format!("dove-agents-none-{}", std::process::id()));
        let agents = discover_agents(&dir, &dir);
        let names: Vec<_> = agents.iter().map(|agent| agent.name.as_str()).collect();
        assert_eq!(names, ["worker", "runner", "reviewer"]);
        let worker = &agents[0];
        assert_eq!((worker.role.as_deref(), worker.output.as_ref()), (Some("worker"), None));
        let core = ["read", "write", "edit", "bash", "search", "files", "graph", "lsp", "build", "service", "web"];
        assert_eq!(worker.tools.as_deref().unwrap(), core, "the core set: no `task`, browser or desktop");
        assert_eq!(agents[2].tools.as_deref().unwrap(), ["read", "search", "files", "graph", "bash"], "a reviewer can't edit");
        assert!(worker.mcp, "workers get MCP");
        assert!(!agents[1].mcp && !agents[2].mcp, "runner and reviewer don't");
        assert!(agents.iter().all(|agent| !agent.system_prompt.trim().is_empty() && !agent.description.is_empty()));
        let runner = &agents[1];
        assert_eq!(runner.role.as_deref(), Some("runner"));
        assert_eq!(runner.thinking, Some(Effort::Low));
        assert_eq!(runner.tools.as_deref().unwrap(), ["read", "search", "files", "graph"]);
        let output = runner.output.as_ref().unwrap();
        assert_eq!(output["type"], "object");
        assert_eq!(output["required"], json!(["summary", "files"]));
        assert_eq!(output["properties"]["summary"]["type"], "string");
        assert_eq!(output["properties"]["files"]["type"], "array");
        assert_eq!(output["properties"]["files"]["items"]["type"], "object");
        assert_eq!(output["properties"]["files"]["items"]["required"], json!(["path", "note"]));
        assert_eq!(output["properties"]["files"]["items"]["properties"]["path"]["type"], "string");
        assert_eq!(output["properties"]["details"]["type"], "string");
        let reviewer = &agents[2];
        assert_eq!(reviewer.role.as_deref(), Some("reviewer"));
        let output = reviewer.output.as_ref().unwrap();
        assert_eq!(output["type"], "object");
        assert_eq!(output["required"], json!(["verdict", "summary", "issues"]));
        assert_eq!(output["properties"]["verdict"]["type"], "string");
        assert_eq!(output["properties"]["verdict"]["enum"], json!(["approve", "changes"]));
        assert_eq!(output["properties"]["issues"]["type"], "array");
        assert_eq!(output["properties"]["issues"]["items"]["type"], "object");
        assert_eq!(output["properties"]["issues"]["items"]["required"], json!(["path", "severity", "problem", "fix"]));
        let issue = &output["properties"]["issues"]["items"]["properties"];
        assert_eq!(issue["severity"]["type"], "string");
        assert_eq!(issue["severity"]["enum"], json!(["blocker", "major", "minor"]));
        let fields: Vec<&str> = issue.as_object().unwrap().keys().map(String::as_str).collect();
        for field in ["path", "severity", "problem", "fix"] {
            assert!(fields.contains(&field), "dove-review reads `{field}`");
        }
        assert_eq!(output["properties"]["summary"]["type"], "string");
    }

    #[test]
    fn project_beats_user_beats_bundled() {
        let root = std::env::temp_dir().join(format!("dove-agents-{}-{:?}", std::process::id(), std::thread::current().id()));
        let cwd = root.join("repo").join("sub");
        let agent_dir = root.join("agent");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(root.join("repo/.flock/agents")).unwrap();
        fs::create_dir_all(agent_dir.join("agents")).unwrap();
        fs::write(
            root.join("repo/.flock/agents/runner.md"),
            "---\nname: runner\ndescription: project runner\ntools: [read, grep]\nrole: \"@runner\"\nmodel:\n  - openai/gpt-5\n  - anthropic/claude-haiku-5-5\n---\nProject body\n",
        )
        .unwrap();
        fs::write(agent_dir.join("agents/runner.md"), "---\nname: runner\ndescription: user runner\n---\nUser body\n").unwrap();
        fs::write(
            agent_dir.join("agents/writer.md"),
            "---\r\nname: writer # inline comment\r\ndescription: >\r\n  writes\r\n  docs\r\nthinking: HIGH\r\nisolated: true\r\n---\r\nWrite.\r\n",
        )
        .unwrap();
        fs::write(agent_dir.join("agents/broken.md"), "no frontmatter").unwrap();

        let agents = discover_agents(&cwd, &agent_dir);
        let names: Vec<_> = agents.iter().map(|agent| agent.name.as_str()).collect();
        assert_eq!(names, ["runner", "writer", "worker", "reviewer"]);
        assert_eq!(agents[0].description, "project runner");
        assert_eq!(agents[0].role.as_deref(), Some("runner"));
        assert_eq!(agents[0].tools, Some(vec!["read".to_owned(), "search".to_owned()]), "`grep` is read as `search`");
        assert_eq!(agents[0].model, ["openai/gpt-5", "anthropic/claude-haiku-5-5"]);
        assert_eq!(agents[0].system_prompt, "Project body");
        assert_eq!(agents[1].description, "writes docs");
        assert_eq!(agents[1].thinking, Some(Effort::High));
        assert!(agents[1].isolated && !agents[0].isolated);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn yaml_subset() {
        let map = parse_yaml("a: 1\nb:\n  c: 'x: y'\n  d: [1, two]\ne: true\n");
        assert_eq!(Value::Object(map), json!({ "a": 1, "b": { "c": "x: y", "d": [1, "two"] }, "e": true }));
    }

    #[test]
    fn custom_jtd_agent_definition_normalizes_to_json_schema() {
        let md = "\
---
name: auditor
description: Checks files.
output:
  properties:
    verdict:
      enum: [pass, fail]
      metadata:
        description: Overall verdict.
    items:
      elements:
        properties:
          file:
            type: string
          line:
            type: int32
  optionalProperties:
    notes:
      type: string
---
Audit the diff.
";
        let def = parse_agent(md).unwrap();
        let output = def.output.unwrap();
        assert_eq!(output["type"], "object");
        assert_eq!(output["required"], json!(["items", "verdict"]));
        assert!(output.get("optionalProperties").is_none());
        assert_eq!(output["properties"]["verdict"]["description"], "Overall verdict.");
        assert_eq!(output["properties"]["items"]["type"], "array");
        assert_eq!(output["properties"]["items"]["items"]["type"], "object");
        assert_eq!(output["properties"]["items"]["items"]["required"], json!(["file", "line"]));
        assert_eq!(output["properties"]["items"]["items"]["properties"]["line"]["type"], "integer");
        assert_eq!(output["properties"]["notes"]["type"], "string");
    }
}
