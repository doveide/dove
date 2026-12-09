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

// ===== compat =====
// Other agents' skill folders dove has always read, after its own roots:
// `.agent/skills` (singular) in the project, and `.agents/skills` and
// `.agent/skills` in the user's home.
/// `(relative path, under the home instead of the project)`.
const COMPAT_ROOTS: [(&str, bool); 3] = [(".agent/skills", false), (".agents/skills", true), (".agent/skills", true)];
// ===== end compat =====

/// One skill as the prompt lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    /// On one line.
    pub description: String,
    /// Its `SKILL.md`.
    pub path: PathBuf,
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
fn roots(cwd: &Path, home: &Path, agent_dir: &Path) -> Vec<PathBuf> {
    let dirs = project_dirs(cwd);
    let mut roots: Vec<PathBuf> = PROJECT_ROOTS.iter().flat_map(|root| dirs.iter().map(move |dir| dir.join(root))).collect();
    roots.push(agent_dir.join("skills"));
    for (root, in_home) in COMPAT_ROOTS {
        if in_home {
            roots.push(home.join(root));
        } else {
            roots.extend(dirs.iter().map(|dir| dir.join(root)));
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
    for root in roots(cwd, home, agent_dir) {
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
            match read_skill(&text, &file) {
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

/// The skill `file` describes: the frontmatter's `name` (its folder's name
/// when it gives none) and `description`; `Err` says why it can't be listed.
fn read_skill(text: &str, file: &Path) -> Result<Skill, String> {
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
    Ok(Skill { name, description, path: file.to_path_buf() })
}

/// `text`'s whitespace runs as single spaces.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The string fields of `text`'s frontmatter, the block between a first
/// line `---` and the next `---`; `None` without one. Read as YAML; a
/// block that isn't valid YAML (an unquoted `: ` inside a description is
/// common) is read a line at a time as `key: value`, indented lines
/// continuing the value above.
fn frontmatter(text: &str) -> Option<Vec<(String, String)>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let block: Vec<&str> = lines.by_ref().take_while(|line| line.trim_end() != "---").collect();
    let block = block.join("\n");
    if let Ok(Yaml::Mapping(map)) = serde_yaml_ng::from_str::<Yaml>(&block) {
        return Some(
            map.into_iter()
                .filter_map(|(key, value)| match (key, value) {
                    (Yaml::String(key), Yaml::String(value)) => Some((key, value)),
                    _ => None,
                })
                .collect(),
        );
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
    Some(fields)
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
        let read = |text: &str| read_skill(text, file).map(|skill| (skill.name, skill.description));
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
    }
}
