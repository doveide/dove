//! New project (147295's "New project"): a name, a place, an optional
//! starter (Empty, Rust app, Rust library, TypeScript, Python) and git, on
//! by default. Create makes the folder the starter's way (`cargo new` for
//! Rust, the files themselves for the others), starts git, and hands the
//! folder to the shell.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ui;
use crate::theme::{tokens, with_alpha};

/// What a new project starts from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Starter {
    Empty,
    RustApp,
    RustLibrary,
    TypeScript,
    Python,
}

impl Starter {
    pub const ALL: [Starter; 5] = [Starter::Empty, Starter::RustApp, Starter::RustLibrary, Starter::TypeScript, Starter::Python];

    pub fn label(self) -> &'static str {
        match self {
            Starter::Empty => "Empty",
            Starter::RustApp => "Rust app",
            Starter::RustLibrary => "Rust library",
            Starter::TypeScript => "TypeScript",
            Starter::Python => "Python",
        }
    }

    /// What Create does, under the dialog.
    pub fn note(self) -> &'static str {
        match self {
            Starter::Empty => "Makes the folder with a README",
            Starter::RustApp => "Runs cargo new for you",
            Starter::RustLibrary => "Runs cargo new --lib for you",
            Starter::TypeScript => "Writes package.json, tsconfig.json and src/index.ts",
            Starter::Python => "Writes pyproject.toml and main.py",
        }
    }
}

/// Why `name` can't be a new folder in `parent`, if it can't.
pub fn check_name(name: &str, parent: &Path) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("Give it a name.".into());
    }
    if name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || name == "." || name == ".." {
        return Some("A folder name can't have / \\ : * ? \" < > |".into());
    }
    if parent.join(name).exists() {
        return Some(format!("{name} is already there."));
    }
    None
}

/// The files a starter writes itself (`cargo new` writes Rust's).
pub fn starter_files(starter: Starter, name: &str) -> Vec<(&'static str, String)> {
    let package = name.to_lowercase().replace(' ', "-");
    match starter {
        Starter::Empty => vec![("README.md", format!("# {name}\n"))],
        Starter::TypeScript => vec![
            (
                "package.json",
                format!(
                    "{{\n  \"name\": \"{package}\",\n  \"version\": \"0.1.0\",\n  \"type\": \"module\",\n  \"scripts\": {{\n    \"build\": \"tsc\",\n    \"start\": \"node dist/index.js\"\n  }},\n  \"devDependencies\": {{\n    \"typescript\": \"^5.6.0\"\n  }}\n}}\n"
                ),
            ),
            (
                "tsconfig.json",
                "{\n  \"compilerOptions\": {\n    \"target\": \"ES2022\",\n    \"module\": \"NodeNext\",\n    \"moduleResolution\": \"NodeNext\",\n    \"outDir\": \"dist\",\n    \"strict\": true\n  },\n  \"include\": [\"src\"]\n}\n".into(),
            ),
            ("src/index.ts", "console.log(\"Hello from TypeScript\");\n".into()),
            (".gitignore", "node_modules/\ndist/\n".into()),
            ("README.md", format!("# {name}\n")),
        ],
        Starter::Python => vec![
            ("pyproject.toml", format!("[project]\nname = \"{package}\"\nversion = \"0.1.0\"\nrequires-python = \">=3.10\"\n")),
            ("main.py", "def main():\n    print(\"Hello from Python\")\n\n\nif __name__ == \"__main__\":\n    main()\n".into()),
            (".gitignore", "__pycache__/\n.venv/\n".into()),
            ("README.md", format!("# {name}\n")),
        ],
        Starter::RustApp | Starter::RustLibrary => Vec::new(),
    }
}

fn run(program: &str, args: &[&str], cwd: &Path) -> Result<(), String> {
    let path = dove_os::paths::find_program(program).ok_or_else(|| match program {
        "cargo" => "cargo isn't installed. Install Rust from rustup.rs, or pick another starter.".to_string(),
        _ => format!("{program} isn't installed."),
    })?;
    let mut command = std::process::Command::new(path);
    command.args(args).current_dir(cwd).stdin(std::process::Stdio::null());
    dove_os::spawn::quiet(&mut command);
    let output = command.output().map_err(|err| format!("Couldn't run {program}: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(said.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or("it failed").trim_start_matches("error: ").to_string())
}

/// Make the project: blocking, off the UI thread.
pub fn create(name: &str, parent: &Path, starter: Starter, git: bool) -> Result<PathBuf, String> {
    let name = name.trim();
    if let Some(problem) = check_name(name, parent) {
        return Err(problem);
    }
    std::fs::create_dir_all(parent).map_err(|err| format!("Couldn't make {}: {err}", parent.display()))?;
    let root = parent.join(name);
    match starter {
        Starter::RustApp | Starter::RustLibrary => {
            let mut args = vec!["new", name, "--vcs", if git { "git" } else { "none" }];
            if starter == Starter::RustLibrary {
                args.push("--lib");
            }
            run("cargo", &args, parent)?;
        }
        _ => {
            for (file, text) in starter_files(starter, name) {
                let path = root.join(file);
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|err| format!("Couldn't make {}: {err}", dir.display()))?;
                }
                std::fs::write(&path, text).map_err(|err| format!("Couldn't write {}: {err}", path.display()))?;
            }
            if git {
                run("git", &["init", "--quiet"], &root)?;
            }
        }
    }
    Ok(root)
}

/// What the dialog asks of the shell.
pub enum NewProjectEvent {
    /// Make this project (the shell runs [`create`] and opens it).
    Create {
        name: String,
        parent: PathBuf,
        starter: Starter,
        git: bool,
    },
    Close,
}

pub struct NewProjectDialog {
    name: Entity<InputState>,
    parent: PathBuf,
    starter: Starter,
    git: bool,
    /// Why Create didn't make it, or that it is making it.
    pub problem: Option<String>,
    pub busy: bool,
    tried: bool,
    _events: Subscription,
}

impl EventEmitter<NewProjectEvent> for NewProjectDialog {}

impl NewProjectDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("my-project"));
        name.update(cx, |field, cx| field.focus(window, cx));
        let events = cx.subscribe_in(&name, window, |this, _, event: &InputEvent, _, cx| match event {
            InputEvent::Change => {
                this.problem = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.create(cx),
            _ => {}
        });
        Self {
            name,
            parent: super::clone_dialog::default_parent(),
            starter: Starter::Empty,
            git: true,
            problem: None,
            busy: false,
            tried: false,
            _events: events,
        }
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.tried = true;
        let name = self.name.read(cx).value().trim().to_string();
        if let Some(problem) = check_name(&name, &self.parent) {
            self.problem = Some(problem);
            cx.notify();
            return;
        }
        self.busy = true;
        cx.emit(NewProjectEvent::Create { name, parent: self.parent.clone(), starter: self.starter, git: self.git });
        cx.notify();
    }

    fn pick_parent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Make the project in".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(parent) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.parent = parent;
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

impl Render for NewProjectDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let focused = self.name.read(cx).focus_handle(cx).is_focused(window);
        let this = cx.entity().downgrade();
        let starters = Starter::ALL.iter().fold(div().flex().gap(px(8.)), |row, starter| {
            let on = *starter == self.starter;
            let starter = *starter;
            row.child(
                div()
                    .id(SharedString::from(format!("starter-{}", starter.label())))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .w(px(90.))
                    .py(px(10.))
                    .px(px(6.))
                    .rounded(px(9.))
                    .cursor_pointer()
                    .map(|this| {
                        if on {
                            this.bg(with_alpha(t.blue, 0x1a)).border(px(1.5)).border_color(t.blue)
                        } else {
                            this.bg(t.surface_subtle).border_1().border_color(t.border_subtle).hover(|this| this.bg(t.surface_hover))
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.starter = starter;
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if starter == Starter::Empty { IconName::FileText } else { IconName::Braces }).size(px(13.)).text_color(
                            match (starter, on) {
                                (Starter::Empty, _) => t.text_secondary,
                                (_, true) => t.text,
                                _ => t.blue,
                            },
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(14.))
                            .text_color(if on { t.text } else { t.text_secondary })
                            .child(starter.label()),
                    ),
            )
        });
        ui::card("new-project", 560., &t)
            .child(ui::head(
                Some(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text).into_any_element()),
                "New project",
                move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.emit(NewProjectEvent::Close));
                },
                &t,
            ))
            .child(
                ui::body()
                    .child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex_1()
                                    // Its error wraps under the field rather
                                    // than widening the column (and pushing In
                                    // off the card).
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(ui::field_label("Name", &t))
                                    .child(
                                        ui::field_frame(focused, self.problem.is_some() && self.tried, &t)
                                            .child(Input::new(&self.name).appearance(false).px_0().py_0().text_size(px(12.5))),
                                    )
                                    .when_some(self.problem.clone().filter(|_| self.tried), |this, problem| {
                                        this.child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.red).child(problem))
                                    }),
                            )
                            .child(
                                div().flex_1().min_w_0().flex().flex_col().gap(px(6.)).child(ui::field_label("In", &t)).child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            ui::field_frame(false, false, &t)
                                                .flex_1()
                                                .min_w_0()
                                                .child(Icon::new(IconName::FolderOpen).size(px(14.)).text_color(t.text_muted))
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(12.5))
                                                        .text_color(t.text)
                                                        .child(self.parent.display().to_string()),
                                                ),
                                        )
                                        .child(
                                            ui::outline_btn("new-project-place", "…", None, &t)
                                                .on_click(cx.listener(|this, _, window, cx| this.pick_parent(window, cx))),
                                        ),
                                ),
                            ),
                    )
                    .child(div().flex().flex_col().gap(px(6.)).child(ui::field_label("Start from", &t)).child(starters))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child("Start git"))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .line_height(px(14.))
                                            .text_color(t.text_muted)
                                            .child("Needed for agents to work on their own branches"),
                                    ),
                            )
                            .child(crate::pages::settings::kit::toggle("new-project-git", self.git, &t, {
                                let this = cx.entity().downgrade();
                                move |on, _, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        this.git = on;
                                        cx.notify();
                                    });
                                }
                            })),
                    ),
            )
            .child(
                ui::foot(&t)
                    .child(ui::foot_note(if self.busy { "Making it…" } else { self.starter.note() }, &t))
                    .child(
                        ui::outline_btn("new-project-cancel", "Cancel", None, &t)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(NewProjectEvent::Close))),
                    )
                    .child(
                        ui::blue_btn("new-project-create", "Create", None, &t)
                            .when(self.busy, |this| this.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_name_must_make_a_new_folder() {
        let parent = std::env::temp_dir().join(format!("dove-new-project-{}", std::process::id()));
        std::fs::create_dir_all(parent.join("taken")).unwrap();
        assert!(check_name("  ", &parent).is_some());
        assert!(check_name("a/b", &parent).is_some());
        assert_eq!(check_name("taken", &parent).as_deref(), Some("taken is already there."));
        assert_eq!(check_name("tide-gauge", &parent), None);
        std::fs::remove_dir_all(&parent).unwrap();
    }

    #[test]
    fn starters_write_their_own_files_and_git() {
        let parent = std::env::temp_dir().join(format!("dove-new-starters-{}", std::process::id()));
        let root = create("Tide Gauge", &parent, Starter::TypeScript, false).unwrap();
        assert!(root.join("src/index.ts").is_file());
        let package = std::fs::read_to_string(root.join("package.json")).unwrap();
        assert!(package.contains("\"name\": \"tide-gauge\""), "{package}");
        assert!(!root.join(".git").exists());
        let python = create("py", &parent, Starter::Python, true).unwrap();
        assert!(python.join("main.py").is_file());
        if dove_os::paths::find_program("git").is_some() {
            assert!(python.join(".git").is_dir());
        }
        // The same name again is refused, not overwritten.
        assert!(create("py", &parent, Starter::Empty, false).is_err());
        std::fs::remove_dir_all(&parent).unwrap();
    }
}
