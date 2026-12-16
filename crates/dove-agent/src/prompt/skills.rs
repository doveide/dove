//! Skills in the Agent Skills format (agentskills.io): a folder holding a
//! `SKILL.md` whose YAML frontmatter gives the skill's `name` and
//! `description`, with whatever else the skill needs (scripts, references,
//! templates) beside it. The prompt lists each skill by name and
//! description with its file's path; the agent reads the file when a task
//! calls for it, and the folder's other files from there.
//!
//! Roots, the first to name a skill winning:
//!
//! 1. the project's `.dove/skills`, then its `.agents/skills`: in the
//!    working directory, then each directory above it up to the repository
//!    root (the working directory alone outside a repository);
//! 2. the user's own, in dove's agent directory (`%APPDATA%\dove\agent\skills`);
//! 3. [`COMPAT_ROOTS`].
//!
//! A skill folder sits right inside its root. A skill whose description is
//! missing is left out with a warning, which the session shows as a notice.
//!
//! Dove also brings skills of its own for its built-in MCP servers
//! ([`add_bundled`]): listed after all of these, so a skill of the same name
//! the user or the project has wins, and only while their server runs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_yaml_ng::Value as Yaml;

use super::context_files::project_dirs;

/// The file that makes a folder a skill.
const SKILL_FILE: &str = "SKILL.md";
/// The format's limit on a description; anything longer is cut there.
const MAX_DESCRIPTION_CHARS: usize = 1024;

/// dove's own skill folders inside a project, by precedence.
const PROJECT_ROOTS: [&str; 2] = [".dove/skills", ".agents/skills"];

/// A skill that comes with dove, for the MCP server whose tools it uses.
struct Bundled {
    name: &'static str,
    server: &'static str,
    text: &'static str,
}

const BUNDLED: [Bundled; 1] = [Bundled { name: "binary-analysis", server: "zword", text: include_str!("skills/binary-analysis/SKILL.md") }];

/// Where in the agent directory bundled skills are written, so the prompt
/// can point at a file the agent reads.
const BUNDLED_ROOT: &str = "builtin-skills";

// ===== compat =====
// Other agents' skill folders dove reads after its own roots:
// `.agent/skills` (singular) in the project, `.agents/skills` and
// `.agent/skills` in the user's home, plus Claude Code, Codex, Cursor,
// OpenCode, and GitHub Copilot skill folders.
/// `(relative path, under the home instead of the project)`.
const COMPAT_ROOTS: [(&str, bool); 13] = [
    (".agent/skills", false),
    (".agents/skills", true),
    (".agent/skills", true),
    (".claude/skills", false),
    (".codex/skills", false),
    (".cursor/skills", false),
    (".github/skills", false),
    (".opencode/skills", false),
    (".claude/skills", true),
    (".codex/skills", true),
    (".cursor/skills", true),
    (".github/skills", true),
    (".config/opencode/skills", true),
];
// ===== end compat =====

/// Whether a skill came from the project or from a user-wide folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillScope {
    Project,
    Global,
}

/// One skill as the prompt lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    /// On one line.
    pub description: String,
    /// Its `SKILL.md`.
    pub path: PathBuf,
    pub scope: SkillScope,
    /// When `true`, offered in `/` for explicit invocation but omitted from
    /// the model's system prompt.
    pub disable_model_invocation: bool,
}

/// What [`discover_skills`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoundSkills {
    pub skills: Vec<Skill>,
    /// Skills left out and why, for the session's notices.
    pub warnings: Vec<String>,
}

/// The skill folders for an agent in `cwd`, by precedence (see the module
/// docs). `home` holds the compat roots; `agent_dir` is dove's agent
/// directory.
fn roots(cwd: &Path, home: &Path, agent_dir: &Path) -> Vec<(PathBuf, SkillScope)> {
    let dirs = project_dirs(cwd);
    let mut roots: Vec<(PathBuf, SkillScope)> =
        PROJECT_ROOTS.iter().flat_map(|root| dirs.iter().map(move |dir| (dir.join(root), SkillScope::Project))).collect();
    roots.push((agent_dir.join("skills"), SkillScope::Global));
    for (root, in_home) in COMPAT_ROOTS {
        if in_home {
            roots.push((home.join(root), SkillScope::Global));
        } else {
            roots.extend(dirs.iter().map(|dir| (dir.join(root), SkillScope::Project)));
        }
    }
    roots
}

/// The skills an agent in `cwd` can use, in the order of their roots and,
/// within a root, by folder name. A name taken by an earlier root hides
/// later skills of that name.
pub fn discover_skills(cwd: &Path, home: &Path, agent_dir: &Path) -> FoundSkills {
    let mut found = FoundSkills::default();
    let mut names = HashSet::new();
    let mut seen_roots = HashSet::new();
    for (root, scope) in roots(cwd, home, agent_dir) {
        // The same folder reached twice (the home is the project).
        let key = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        if !seen_roots.insert(key) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&root) else { continue };
        let mut files: Vec<PathBuf> = entries.flatten().map(|entry| entry.path().join(SKILL_FILE)).filter(|file| file.is_file()).collect();
        files.sort();
        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                found.warnings.push(format!("Skill {} couldn't be read, so it was left out.", file.display()));
                continue;
            };
            match read_skill(&text, &file, scope) {
                Ok(skill) => {
                    if names.insert(skill.name.clone()) {
                        found.skills.push(skill);
                    }
                }
                Err(why) => found.warnings.push(format!("Skill {} was left out: {why}", file.display())),
            }
        }
    }
    found
}

/// Add to `skills` dove's own skills whose server is one of `servers`,
/// unless a skill of that name is there already. Each is written to
/// `agent_dir/builtin-skills/<name>/SKILL.md` when that file doesn't hold
/// this dove's text; one that can't be written is left out (logged).
pub fn add_bundled(skills: &mut Vec<Skill>, agent_dir: &Path, servers: &[&str]) {
    for bundled in BUNDLED.iter().filter(|bundled| servers.contains(&bundled.server)) {
        if skills.iter().any(|skill| skill.name == bundled.name) {
            continue;
        }
        let file = agent_dir.join(BUNDLED_ROOT).join(bundled.name).join(SKILL_FILE);
        if std::fs::read_to_string(&file).ok().as_deref() != Some(bundled.text) {
            let written =
                std::fs::create_dir_all(file.parent().expect("a skill's folder")).and_then(|()| std::fs::write(&file, bundled.text));
            if let Err(error) = written {
                log::warn!("couldn't write dove's skill {}: {error}", file.display());
                continue;
            }
        }
        skills.push(read_skill(bundled.text, &file, SkillScope::Global).expect("a bundled skill is well formed"));
    }
}

/// The skill `file` describes: the frontmatter's `name` (its folder's name
/// when it gives none) and `description`; `Err` says why it can't be listed.
fn read_skill(text: &str, file: &Path, scope: SkillScope) -> Result<Skill, String> {
    let fields = frontmatter(text).ok_or("its SKILL.md has no frontmatter (a `---` block with `name` and `description`).")?;
    let field = |key: &str| fields.iter().find(|(name, _)| name == key).map(|(_, value)| one_line(value)).filter(|value| !value.is_empty());
    let folder = file.parent().and_then(Path::file_name).map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let name = field("name").unwrap_or(folder);
    let description = field("description").ok_or("its frontmatter has no `description`, which says when to use it.")?;
    let description = if description.chars().count() > MAX_DESCRIPTION_CHARS {
        format!("{}…", description.chars().take(MAX_DESCRIPTION_CHARS - 1).collect::<String>().trim_end())
    } else {
        description
    };
    let disable_model_invocation =
        field("disable-model-invocation").or_else(|| field("disable_model_invocation")).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    Ok(Skill { name, description, path: file.to_path_buf(), scope, disable_model_invocation })
}

/// `text`'s whitespace runs as single spaces.
pub(super) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Split `text` into `(frontmatter_fields, body)`. If `text` does not start
/// with a `---` frontmatter block (closed by `---`), returns `(None, text)`.
pub(super) fn frontmatter_and_body(text: &str) -> (Option<Vec<(String, String)>>, &str) {
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let first_end = stripped.find('\n');
    let first_line = first_end.map_or(stripped, |i| &stripped[..i]);
    if first_line.trim_end() != "---" {
        return (None, stripped);
    }
    let Some(mut cursor) = first_end.map(|i| i + 1) else {
        return (None, stripped);
    };
    let start = cursor;
    let mut close_start = None;
    let mut body_start = stripped.len();
    while cursor <= stripped.len() {
        let rest = &stripped[cursor..];
        let (line, next) = match rest.find('\n') {
            Some(i) => (&rest[..i], cursor + i + 1),
            None => (rest, stripped.len() + 1),
        };
        if line.trim_end() == "---" {
            close_start = Some(cursor);
            body_start = next.min(stripped.len());
            break;
        }
        if next > stripped.len() {
            break;
        }
        cursor = next;
    }
    let Some(close_start) = close_start else {
        return (None, stripped);
    };
    let block = &stripped[start..close_start];
    let fields = parse_frontmatter_block(block);
    (Some(fields), &stripped[body_start..])
}

/// The string fields of `text`'s frontmatter, the block between a first
/// line `---` and the next `---`; `None` without one. Read as YAML; a
/// block that isn't valid YAML (an unquoted `: ` inside a description is
/// common) is read a line at a time as `key: value`, indented lines
/// continuing the value above.
fn frontmatter(text: &str) -> Option<Vec<(String, String)>> {
    frontmatter_and_body(text).0
}

fn parse_frontmatter_block(block: &str) -> Vec<(String, String)> {
    if let Ok(Yaml::Mapping(map)) = serde_yaml_ng::from_str::<Yaml>(block) {
        return map
            .into_iter()
            .filter_map(|(key, value)| match (key, value) {
                (Yaml::String(key), Yaml::String(value)) => Some((key, value)),
                (Yaml::String(key), Yaml::Bool(value)) => Some((key, value.to_string())),
                (Yaml::String(key), Yaml::Number(value)) => Some((key, value.to_string())),
                _ => None,
            })
            .collect();
    }
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in block.lines() {
        match line.split_once(':') {
            Some((key, value)) if !line.starts_with(char::is_whitespace) && !key.trim().is_empty() => {
                let value = value.trim();
                let unquoted = value
                    .strip_prefix('"')
                    .and_then(|rest| rest.strip_suffix('"'))
                    .or_else(|| value.strip_prefix('\'').and_then(|rest| rest.strip_suffix('\'')))
                    .unwrap_or(value);
                fields.push((key.trim().to_owned(), unquoted.to_owned()));
            }
            _ => {
                if let Some((_, value)) = fields.last_mut() {
                    value.push(' ');
                    value.push_str(line.trim());
                }
            }
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::session::testing::TempDir;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn skill(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\n# {name}\n")
    }

    struct World {
        _dir: TempDir,
        home: PathBuf,
        agent: PathBuf,
        repo: PathBuf,
    }

    impl World {
        fn new() -> Self {
            let dir = TempDir::new();
            let (home, agent) = (dir.path().join("home"), dir.path().join("agent"));
            let repo = home.join("code").join("repo");
            std::fs::create_dir_all(repo.join(".git")).unwrap();
            std::fs::create_dir_all(&agent).unwrap();
            Self { home, agent, repo, _dir: dir }
        }

        fn found(&self, cwd: &Path) -> FoundSkills {
            discover_skills(cwd, &self.home, &self.agent)
        }

        /// `(name, description, path under the home or the agent dir)`.
        fn listed(&self, cwd: &Path) -> Vec<(String, String, String)> {
            self.found(cwd)
                .skills
                .into_iter()
                .map(|skill| {
                    let path =
                        skill.path.strip_prefix(&self.home).or_else(|_| skill.path.strip_prefix(self.agent.parent().unwrap())).unwrap();
                    (skill.name, skill.description, path.to_string_lossy().replace('\\', "/"))
                })
                .collect()
        }
    }

    #[test]
    fn a_bundled_skill_is_listed_while_its_server_runs_and_yours_wins() {
        let w = World::new();
        let mut none = w.found(&w.repo).skills;
        add_bundled(&mut none, &w.agent, &["github"]);
        assert!(none.is_empty(), "without its server");

        let file = w.agent.join("builtin-skills/binary-analysis/SKILL.md");
        write(&w.agent, "builtin-skills/binary-analysis/SKILL.md", "an older dove's text");
        let mut skills = w.found(&w.repo).skills;
        add_bundled(&mut skills, &w.agent, &["zword"]);
        assert_eq!(skills.len(), 1);
        assert_eq!(
            (skills[0].name.as_str(), skills[0].path.as_path(), skills[0].scope),
            ("binary-analysis", file.as_path(), SkillScope::Global)
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), BUNDLED[0].text, "written over with this dove's text, for the agent to read");

        write(&w.repo, ".dove/skills/binary-analysis/SKILL.md", &skill("binary-analysis", "Our own way"));
        let mut skills = w.found(&w.repo).skills;
        add_bundled(&mut skills, &w.agent, &["zword"]);
        assert_eq!(skills.iter().map(|skill| skill.description.as_str()).collect::<Vec<_>>(), ["Our own way"]);
    }

    #[test]
    fn roots_are_read_in_precedence_order_and_the_first_name_wins() {
        let w = World::new();
        let sub = w.repo.join("crates").join("app");
        std::fs::create_dir_all(&sub).unwrap();
        write(&w.repo, ".dove/skills/deploy/SKILL.md", &skill("deploy", "Ship a release"));
        write(&w.repo, ".agents/skills/deploy/SKILL.md", &skill("deploy", "shadowed"));
        write(&w.repo, ".agents/skills/review/SKILL.md", &skill("review", "Review a change"));
        write(&sub, ".dove/skills/bench/SKILL.md", &skill("bench", "Benchmark the app"));
        write(&w.agent, "skills/review/SKILL.md", &skill("review", "shadowed too"));
        write(&w.agent, "skills/notes/SKILL.md", &skill("notes", "Keep notes"));
        // Compat roots come last.
        write(&w.repo, ".agent/skills/notes/SKILL.md", &skill("notes", "shadowed"));
        write(&w.repo, ".agent/skills/triage/SKILL.md", &skill("triage", "Triage issues"));
        write(&w.home, ".agents/skills/lint/SKILL.md", &skill("lint", "Lint the code"));
        write(&w.home, ".agent/skills/fmt/SKILL.md", &skill("fmt", "Format the code"));
        // Above the repository root: not the project's.
        write(&w.home, "code/.dove/skills/outside/SKILL.md", &skill("outside", "no"));
        // Not right inside a root.
        write(&w.repo, ".dove/skills/group/inner/SKILL.md", &skill("inner", "no"));
        let listed = w.listed(&sub);
        let names: Vec<(&str, &str)> = listed.iter().map(|(name, _, path)| (name.as_str(), path.as_str())).collect();
        assert_eq!(
            names,
            [
                ("bench", "code/repo/crates/app/.dove/skills/bench/SKILL.md"),
                ("deploy", "code/repo/.dove/skills/deploy/SKILL.md"),
                ("review", "code/repo/.agents/skills/review/SKILL.md"),
                ("notes", "agent/skills/notes/SKILL.md"),
                ("triage", "code/repo/.agent/skills/triage/SKILL.md"),
                ("lint", ".agents/skills/lint/SKILL.md"),
                ("fmt", ".agent/skills/fmt/SKILL.md"),
            ]
        );
        assert!(w.found(&sub).warnings.is_empty());
    }

    #[test]
    fn outside_a_repository_only_the_working_directory_counts() {
        let w = World::new();
        let loose = w.home.join("scratch").join("notes");
        std::fs::create_dir_all(&loose).unwrap();
        write(&w.home, "scratch/.dove/skills/up/SKILL.md", &skill("up", "above"));
        write(&loose, ".dove/skills/here/SKILL.md", &skill("here", "right here"));
        let names: Vec<String> = w.listed(&loose).into_iter().map(|(name, ..)| name).collect();
        assert_eq!(names, ["here"]);
    }

    #[test]
    fn a_skill_without_a_description_is_left_out_with_a_warning() {
        let w = World::new();
        write(&w.repo, ".dove/skills/bare/SKILL.md", "---\nname: bare\n---\nBody\n");
        write(&w.repo, ".dove/skills/blank/SKILL.md", "---\nname: blank\ndescription: \"  \"\n---\n");
        write(&w.repo, ".dove/skills/plain/SKILL.md", "# No frontmatter\n");
        write(&w.repo, ".dove/skills/fine/SKILL.md", &skill("fine", "Works"));
        let found = w.found(&w.repo);
        assert_eq!(found.skills.iter().map(|skill| skill.name.as_str()).collect::<Vec<_>>(), ["fine"]);
        assert_eq!(found.warnings.len(), 3, "{:?}", found.warnings);
        assert!(found.warnings[0].contains("bare") && found.warnings[0].contains("no `description`"), "{:?}", found.warnings);
        assert!(found.warnings[1].contains("blank") && found.warnings[1].contains("no `description`"));
        assert!(found.warnings[2].contains("plain") && found.warnings[2].contains("no frontmatter"));
    }

    #[test]
    fn frontmatter_reads_yaml_and_forgives_what_isnt() {
        let file = Path::new("/skills/pdf-tools/SKILL.md");
        let read = |text: &str| read_skill(text, file, SkillScope::Project).map(|skill| (skill.name, skill.description));
        let folded = "---\nname: pdf\ndescription: >\n  Fill PDF forms.\n  Use when a PDF is mentioned.\nlicense: MIT\n---\nBody";
        assert_eq!(read(folded), Ok(("pdf".into(), "Fill PDF forms. Use when a PDF is mentioned.".into())));
        let quoted = "---\r\nname: 'pdf'\r\ndescription: \"Fill: forms\"\r\n---\r\n";
        assert_eq!(read(quoted), Ok(("pdf".into(), "Fill: forms".into())));
        // Not YAML (`: ` inside a plain value): read line by line.
        let loose = "---\nname: pdf\ndescription: Use when: the user mentions a PDF\n  or a form\n---\n";
        assert_eq!(read(loose), Ok(("pdf".into(), "Use when: the user mentions a PDF or a form".into())));
        // No `name`: the folder's.
        assert_eq!(read("\u{feff}---\ndescription: Fill forms\n---\n"), Ok(("pdf-tools".into(), "Fill forms".into())));
        let long = format!("---\nname: pdf\ndescription: {}\n---\n", "word ".repeat(400));
        let (_, description) = read(&long).unwrap();
        assert!(description.chars().count() <= MAX_DESCRIPTION_CHARS && description.ends_with('…'), "{description}");
        assert!(description.starts_with("word word"));

        let manual = read_skill(
            "---\nname: release\ndescription: Cut a release\ndisable-model-invocation: true\n---\nSteps",
            file,
            SkillScope::Global,
        )
        .unwrap();
        assert!(manual.disable_model_invocation);
        assert_eq!(manual.scope, SkillScope::Global);
    }

    #[test]
    fn discovers_claude_codex_cursor_github_and_opencode_skills() {
        let w = World::new();
        write(&w.repo, ".claude/skills/c-proj/SKILL.md", &skill("c-proj", "Claude project skill"));
        write(&w.repo, ".cursor/skills/cur-proj/SKILL.md", &skill("cur-proj", "Cursor project skill"));
        write(&w.repo, ".github/skills/gh-proj/SKILL.md", &skill("gh-proj", "GitHub project skill"));
        write(&w.home, ".claude/skills/c-home/SKILL.md", &skill("c-home", "Claude global skill"));
        write(&w.home, ".codex/skills/x-home/SKILL.md", &skill("x-home", "Codex global skill"));
        write(&w.home, ".config/opencode/skills/oc-home/SKILL.md", &skill("oc-home", "OpenCode global skill"));
        let found = w.found(&w.repo);
        let names: Vec<(&str, SkillScope)> = found.skills.iter().map(|s| (s.name.as_str(), s.scope)).collect();
        assert_eq!(
            names,
            [
                ("c-proj", SkillScope::Project),
                ("cur-proj", SkillScope::Project),
                ("gh-proj", SkillScope::Project),
                ("c-home", SkillScope::Global),
                ("x-home", SkillScope::Global),
                ("oc-home", SkillScope::Global),
            ]
        );
    }
}
