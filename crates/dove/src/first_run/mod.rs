//! The first launch (frames 143221 welcome, 144228 connect a model, 145075
//! who does what, 143986 clone from GitHub, and the sheet 145946 "First
//! launch · every step and what can go wrong").
//!
//! It fills the window between the top bar and the status bar, in three
//! steps (four on macOS):
//!
//! 1. **Project**: open a folder, clone one from GitHub, or make a new one
//!    (or drop a folder anywhere on the window); a folder without git is
//!    offered git. Bringing VS Code's or Cursor's settings over is offered
//!    too.
//! 2. **Connect a model** ([`connect`]).
//! 3. **Who does what** ([`roles`]).
//! 4. **Permissions** (macOS): what macOS lets Dove use, each with its
//!    status and the button that asks for it
//!    ([`crate::system_permissions`]). Every row may be skipped.
//!
//! "Open dove" opens the project (a clone still running opens when it is
//! done); "Set this up later" leaves the window as it is. Either way
//! `first_run_done` is set and the first launch doesn't show again; a
//! settings file from before this first launch counts as done when it has
//! one ([`migrate`]). Help › Welcome shows it again.
//!
//! The window's projects ([`crate::projects::ProjectShell`]) own it: they
//! run the folder picker, the clone and New project, and are told through
//! [`FirstRunEvent`].

mod bring;
mod connect;
pub mod keymap;
mod languages;
mod migrate;
mod roles;
pub mod theme_choice;
pub(crate) mod vscode;

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub use self::bring::{BringDialog, BringEvent};
pub use self::migrate::first_run_done;
use self::{connect::Connect, roles::Lean};
use crate::{
    pages::settings::{about, kit},
    projects::ui,
    system_permissions::Permissions,
    theme::{Tokens, tokens, with_alpha},
};

/// What the window's projects do for the first launch.
pub enum FirstRunEvent {
    PickFolder,
    Clone,
    NewProject,
    Bring,
    /// The first launch ended: open its project (`open`), or leave the
    /// window as it is.
    Finish {
        open: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Project,
    Connect,
    Roles,
    Permissions,
}

impl Step {
    /// The steps this Dove shows, in order: Permissions only on macOS.
    fn shown() -> &'static [Step] {
        if dove_os::privacy::supported() {
            &[Step::Project, Step::Connect, Step::Roles, Step::Permissions]
        } else {
            &[Step::Project, Step::Connect, Step::Roles]
        }
    }

    fn label(self) -> &'static str {
        match self {
            Step::Project => "Project",
            Step::Connect => "Connect a model",
            Step::Roles => "Who does what",
            Step::Permissions => "Permissions",
        }
    }
}

/// The project the first launch picked.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub root: PathBuf,
    /// The clone making it, while it runs.
    pub clone: Option<u64>,
    /// Its files, once counted.
    pub files: Option<usize>,
    /// It came from a clone.
    pub cloned: bool,
}

/// The first launch's own dialogs.
#[derive(Clone, Debug, PartialEq)]
enum Dialog {
    /// "Track sp-site with git?"
    Git(PathBuf),
    WithoutAi,
}

/// How many files `root` holds, as a project counts them: not in `.git`,
/// `node_modules`, `target` or other hidden or build folders. Stops at
/// `limit`.
pub fn count_files(root: &Path, limit: usize) -> usize {
    const SKIP: [&str; 6] = ["node_modules", "target", "dist", "build", "__pycache__", ".venv"];
    let mut count = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !name.starts_with('.') && !SKIP.contains(&name.as_ref()) {
                    stack.push(entry.path());
                }
            } else {
                count += 1;
                if count >= limit {
                    return count;
                }
            }
        }
    }
    count
}

/// "1,204".
pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub struct FirstRun {
    step: Step,
    pending: Option<Pending>,
    dialog: Option<Dialog>,
    search: Entity<InputState>,
    key: Entity<InputState>,
    connect: Connect,
    lean: Lean,
    roles_picked: bool,
    focus: FocusHandle,
    counting: Option<Task<()>>,
    languages: Option<Entity<languages::Languages>>,
    show_languages: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FirstRunEvent> for FirstRun {}

impl Focusable for FirstRun {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FirstRun {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let count = dove_llm::catalog::spec::providers().login_roster().count();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(format!("Search {count} providers")));
        let key = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Paste a key"));
        let mut subscriptions = vec![
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
            cx.subscribe(&key, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => this.key_changed(cx),
                InputEvent::PressEnter { .. } => this.connect_key(cx),
                _ => {}
            }),
        ];
        // The Permissions step's rows turn on as macOS reports them.
        if let Some(permissions) = Permissions::global(cx) {
            subscriptions.push(cx.observe(&permissions, |_, _, cx| cx.notify()));
        }
        Self {
            step: Step::Project,
            pending: None,
            dialog: None,
            search,
            key,
            connect: Connect::default(),
            lean: Lean::Balanced,
            roles_picked: false,
            focus: cx.focus_handle(),
            counting: None,
            languages: None,
            show_languages: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    /// A project was picked (opened, dropped, made, or being cloned by job
    /// `clone`): on to connecting a model.
    pub fn chose(&mut self, root: PathBuf, clone: Option<u64>, cx: &mut Context<Self>) {
        let cloned = clone.is_some();
        self.pending = Some(Pending { root: root.clone(), clone, files: None, cloned });
        if !cloned {
            self.count(cx);
            if crate::projects::git_dir(&root).is_none() {
                self.dialog = Some(Dialog::Git(root));
            }
        }
        self.go(Step::Connect, cx);
    }

    /// The clone `id` ended: the project is there, or the pick is undone.
    pub fn clone_ended(&mut self, id: u64, done: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.as_mut().filter(|pending| pending.clone == Some(id)) else { return };
        if done {
            pending.clone = None;
            self.count(cx);
        } else {
            self.pending = None;
            self.go(Step::Project, cx);
        }
        cx.notify();
    }

    fn count(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.pending.as_ref().map(|pending| pending.root.clone()) else { return };
        self.counting = Some(cx.spawn(async move |this, cx| {
            let counted = root.clone();
            let files = cx.background_executor().spawn(async move { count_files(&counted, 1_000_000) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(pending) = this.pending.as_mut().filter(|pending| pending.root == root) {
                    pending.files = Some(files);
                    cx.notify();
                }
            });
        }));
    }

    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        self.step = step;
        match step {
            Step::Connect => self.start_probing(cx),
            Step::Roles => self.enter_roles(cx),
            Step::Permissions => Permissions::refresh_global(cx),
            Step::Project => {}
        }
        cx.notify();
    }

    /// The status bar's words while the first launch shows.
    pub fn status_note(&self, cx: &App) -> Option<String> {
        let pending = self.pending.as_ref()?;
        let name = crate::projects::start::name_of(&pending.root);
        match pending.clone {
            Some(id) => {
                let percent = crate::projects::clone_lines(id, cx).map_or(0, |lines| lines.2);
                Some(format!("Cloning {name} in the background · {percent}%"))
            }
            None if pending.cloned => Some(format!("{name} · cloned")),
            None => Some(name),
        }
    }

    fn start_git(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.dialog = None;
        cx.spawn(async move |_, cx| {
            let made = cx
                .background_executor()
                .spawn(async move {
                    let git = dove_os::paths::find_program("git").ok_or_else(|| "git isn't installed.".to_string())?;
                    let mut command = std::process::Command::new(git);
                    command.args(["init", "--quiet"]).current_dir(&root).stdin(std::process::Stdio::null());
                    dove_os::spawn::quiet(&mut command);
                    let output = command.output().map_err(|err| format!("Couldn't run git: {err}"))?;
                    if output.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&output.stderr).trim().to_string()) }
                })
                .await;
            if let Err(error) = made {
                log::warn!("git init: {error}");
            }
        })
        .detach();
        cx.notify();
    }

    // ----- Drawing -----

    /// The steps across the top. A step before the current one, and the
    /// Permissions step once it is answered, shows a check.
    fn steps(&self, t: &Tokens, cx: &App) -> Div {
        let answered = Permissions::global(cx).is_some_and(|permissions| permissions.read(cx).answered());
        let shown = Step::shown();
        let at = shown.iter().position(|step| *step == self.step).unwrap_or(0);
        shown.iter().enumerate().fold(div().flex().items_center().gap(px(10.)), |row, (ix, step)| {
            let badge = div().flex().flex_none().items_center().justify_center().size(px(20.)).rounded(px(10.));
            let number =
                |color: Hsla| div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(color).child((ix + 1).to_string());
            let badge = if ix < at || (*step == Step::Permissions && answered) {
                badge.bg(with_alpha(t.green, 0x2e)).child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green))
            } else if ix == at {
                badge.bg(t.blue).child(number(gpui_kit::white()))
            } else {
                badge.bg(t.veil(0x14)).child(number(t.text_muted))
            };
            row.when(ix > 0, |row| row.child(div().w(px(28.)).h(px(1.)).bg(t.veil(0x29)))).child(
                div().flex().items_center().gap(px(7.)).child(badge).child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(15.))
                        .when(ix == at, |this| this.font_weight(FontWeight::MEDIUM))
                        .text_color(if ix <= at { t.text } else { t.text_muted })
                        .child(step.label()),
                ),
            )
        })
    }

    fn finish(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.languages.as_ref().is_some_and(|languages| languages.read(cx).running(cx)) {
            self.show_languages = true;
            self.focus.focus(window, cx);
            cx.notify();
        } else {
            cx.emit(FirstRunEvent::Finish { open });
        }
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let card =
            |id: &'static str, tile_bg: Hsla, icon: AnyElement, title: &'static str, text: &'static str, event: fn() -> FirstRunEvent| {
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .w(px(204.))
                    .h(px(136.))
                    .pt(px(16.))
                    .px(px(16.))
                    .pb(px(14.))
                    .rounded(px(12.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.veil(0x14))
                    .cursor_pointer()
                    .hover(|this| this.bg(t.raised_bg.blend(t.veil(0x08))).border_color(t.veil(0x33)))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(event())))
                    .child(ui::tile(34., 8., tile_bg, icon))
                    .child(div().h(px(2.)))
                    .child(div().text_size(px(14.)).line_height(px(17.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                    .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_muted).child(text))
            };
        div()
            .flex()
            .flex_col()
            .items_center()
            .size_full()
            .child(div().h(px(84.)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .w(px(660.))
                    .child(crate::kit::dove_tile(72., 18., 37.45, &t).shadow(vec![t.drop_shadow(10., 30., 0x80)]))
                    .child(div().h(px(22.)))
                    .child(div().text_size(px(28.)).line_height(px(34.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Welcome to Dove"))
                    .child(div().h(px(8.)))
                    .child(
                        div()
                            .w(px(520.))
                            .text_center()
                            .text_size(px(14.))
                            .line_height(px(21.))
                            .text_color(t.text_muted)
                            .child("An open-source code editor with AI agents built in. There's no account: your code and your API keys stay on this computer."),
                    )
                    .child(div().h(px(30.)))
                    .child(self.steps(&t, cx))
                    .child(div().h(px(34.)))
                    .child(div().w_full().text_size(px(13.)).line_height(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_secondary).child("Start with a project"))
                    .child(div().h(px(12.)))
                    .child(
                        div()
                            .flex()
                            .gap(px(24.))
                            .child(card(
                                "welcome-open",
                                with_alpha(t.blue, 0x2e),
                                Icon::new(IconName::FolderOpen).size(px(14.)).text_color(t.blue).into_any_element(),
                                "Open a folder",
                                "Any folder on this computer. Git is optional.",
                                || FirstRunEvent::PickFolder,
                            ))
                            .child(card(
                                "welcome-clone",
                                with_alpha(t.text, 0x2e),
                                ui::mark(ui::GITHUB_MARK, 14., t.text).into_any_element(),
                                "Clone from GitHub",
                                "Paste a link. Uses the git and SSH setup you already have.",
                                || FirstRunEvent::Clone,
                            ))
                            .child(card(
                                "welcome-new",
                                with_alpha(t.green, 0x2e),
                                Icon::new(IconName::Plus).size(px(15.)).text_color(t.green).into_any_element(),
                                "New project",
                                "Empty, with git. Or a Rust, Node or Python starter.",
                                || FirstRunEvent::NewProject,
                            )),
                    )
                    .child(div().h(px(16.)))
                    .child(div().text_size(px(12.)).text_color(t.text_faint).child("or drop a folder anywhere on this window"))
                    .child(div().h(px(40.)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .w_full()
                            .pt(px(12.))
                            .pb(px(12.))
                            .pl(px(14.))
                            .pr(px(16.))
                            .rounded(px(10.))
                            .bg(t.veil(0x08))
                            .border_1()
                            .border_color(t.veil(0x12))
                            .child(Icon::new(IconName::ArrowDown).size(px(12.)).text_color(t.text_secondary))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child("Coming from VS Code or Cursor?"))
                                    .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child("Bring your theme, font, keyboard shortcuts and settings. You'll see the list first.")),
                            )
                            .child(ui::outline_btn("welcome-bring", "Bring my settings", None, &t).on_click(cx.listener(|_, _, _, cx| cx.emit(FirstRunEvent::Bring)))),
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .w_full()
                    .px(px(24.))
                    .pb(px(18.))
                    .child(link("welcome-github", ui::GITHUB_MARK, "GitHub", about::GITHUB, &t))
                    .child(link("welcome-discord", ui::DISCORD_MARK, "Discord", about::DISCORD, &t))
                    .child(div().text_size(px(12.)).text_color(t.text_faint).child(concat!("Apache-2.0 license · ", env!("CARGO_PKG_VERSION"))))
                    .child(div().flex_1())
                    .when(cfg!(target_os = "macos"), |footer| {
                        footer.child(ui::outline_btn("welcome-languages", "Install languages", None, &t).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.languages.get_or_insert_with(|| cx.new(languages::Languages::new));
                                this.show_languages = true;
                                cx.notify();
                            }),
                        ))
                    })
                    .child(
                        div()
                            .id("welcome-later")
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .cursor_pointer()
                            .hover(|this| this.opacity(0.8))
                            .on_click(cx.listener(|this, _, window, cx| this.finish(false, window, cx)))
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child("Set this up later"))
                            .child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(t.text_muted)),
                    ),
            )
            .into_any_element()
    }

    /// Steps 2 and 3: the steps, a title and what it is for, `content`, and
    /// the foot with Back and the way on.
    fn render_page(
        &mut self,
        title: &'static str,
        subtitle: &'static str,
        subtitle_width: f32,
        content: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let project_line = self.pending.as_ref().map(|pending| {
            let name = crate::projects::start::name_of(&pending.root);
            match (pending.clone, pending.files) {
                (Some(id), _) => format!("Cloning {name} · {}%", crate::projects::clone_lines(id, cx).map_or(0, |lines| lines.2)),
                (None, Some(files)) => format!("{name} is ready · {} files", thousands(files)),
                (None, None) => format!("{name} is ready"),
            }
        });
        let (status, next): (Option<String>, AnyElement) = match self.step {
            Step::Connect => {
                let any = connect::any_connected(cx);
                (
                    Self::connected_line(cx),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .id("connect-skip")
                                .cursor_pointer()
                                .hover(|this| this.text_color(t.text))
                                .text_size(px(12.5))
                                .text_color(t.text_muted)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dialog = Some(Dialog::WithoutAi);
                                    cx.notify();
                                }))
                                .child("Skip: use Dove without AI for now"),
                        )
                        .child(ui::blue_btn("connect-continue", "Continue", None, &t).on_click(cx.listener(move |this, _, _, cx| {
                            if any {
                                this.go(Step::Roles, cx);
                            } else {
                                this.dialog = Some(Dialog::WithoutAi);
                                cx.notify();
                            }
                        })))
                        .into_any_element(),
                )
            }
            Step::Roles if Step::shown().contains(&Step::Permissions) => (
                project_line,
                ui::blue_btn("roles-continue", "Continue", None, &t)
                    .on_click(cx.listener(|this, _, _, cx| this.go(Step::Permissions, cx)))
                    .into_any_element(),
            ),
            _ => {
                let status = project_line;
                let label = self
                    .pending
                    .as_ref()
                    .map_or_else(|| "Done".to_string(), |pending| format!("Open {}", crate::projects::start::name_of(&pending.root)));
                (
                    status,
                    ui::blue_btn("roles-open", label, Some(IconName::ArrowRight), &t)
                        .on_click(cx.listener(|this, _, window, cx| this.finish(true, window, cx)))
                        .into_any_element(),
                )
            }
        };
        let back = match self.step {
            Step::Permissions => Step::Roles,
            Step::Roles => Step::Connect,
            _ => Step::Project,
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .id("first-run-page")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .items_center()
                    .pt(px(36.))
                    .pb(px(24.))
                    .child(self.steps(&t, cx))
                    .child(div().h(px(26.)))
                    .child(div().text_size(px(24.)).line_height(px(29.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                    .child(div().h(px(8.)))
                    .child(
                        div()
                            .w(px(subtitle_width))
                            .text_center()
                            .text_size(px(13.5))
                            .line_height(px(20.))
                            .text_color(t.text_muted)
                            .child(subtitle),
                    )
                    .child(div().h(px(22.)))
                    .child(content),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .h(px(52.))
                    .px(px(24.))
                    .border_t_1()
                    .border_color(t.veil(0x12))
                    .child(
                        ui::outline_btn("first-run-back", "Back", Some(IconName::ChevronLeft), &t)
                            .on_click(cx.listener(move |this, _, _, cx| this.go(back, cx))),
                    )
                    .child(div().flex_1())
                    .children(status.map(|status| div().text_size(px(12.5)).text_color(t.text_secondary).child(status)))
                    .child(next),
            )
            .into_any_element()
    }

    /// Step 4 (macOS): the permissions' rows, by section, as Settings ›
    /// Permissions has them.
    fn render_permissions(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(permissions) = Permissions::global(cx) else { return div().into_any_element() };
        let permissions = permissions.read(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .w(px(680.))
            .children(crate::system_permissions::model::SECTIONS.iter().map(|(title, listed)| {
                let rows = listed.iter().map(|permission| crate::system_permissions::view::row(*permission, permissions, &t)).collect();
                kit::section(*title, kit::card(rows, &t), &t)
            }))
            .into_any_element()
    }

    fn render_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let dialog = self.dialog.clone()?;
        let close = cx.listener(|this, _, _, cx| {
            this.dialog = None;
            cx.notify();
        });
        let this = cx.entity().downgrade();
        let dismiss = move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.dialog = None;
                cx.notify();
            });
        };
        let card = match dialog {
            Dialog::Git(root) => {
                let name = crate::projects::start::name_of(&root);
                ui::card("first-run-git", 480., &t)
                    .child(ui::head(Some(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text).into_any_element()), format!("Track {name} with git?"), dismiss.clone(), &t))
                    .child(
                        ui::body()
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .line_height(px(19.))
                                    .text_color(t.text_secondary)
                                    .child("Agents work on their own copy of your code, on a separate branch, so they never touch your files until you keep their changes. That needs git."),
                            )
                            .child(ui::note(IconName::Lock, t.text_muted, "Nothing is uploaded. Git only keeps history on this computer.", &t)),
                    )
                    .child(
                        ui::foot(&t)
                            .child(ui::foot_note("Without git, agents can only suggest", &t))
                            .child(ui::outline_btn("first-run-git-no", "Not now", None, &t).on_click(close))
                            .child(ui::blue_btn("first-run-git-yes", "Start git", None, &t).on_click(cx.listener(move |this, _, _, cx| this.start_git(root.clone(), cx)))),
                    )
            }
            Dialog::WithoutAi => ui::card("first-run-no-ai", 460., &t)
                .child(ui::head(None, "Continue without AI?", dismiss.clone(), &t))
                .child(
                    ui::body()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(19.))
                                .text_color(t.text_secondary)
                                .child("You can edit, search, run and use git. Ask AI and agents stay off until you connect a model in Settings › AI and models."),
                        )
                        .child(ui::note(IconName::Lightbulb, t.yellow, "Ollama is free and needs no key, if you want something local.", &t)),
                )
                .child(
                    ui::foot(&t)
                        .child(div().flex_1())
                        .child(ui::outline_btn("first-run-go-back", "Go back", None, &t).on_click(close))
                        .child(ui::light_btn("first-run-no-ai-go", "Continue without AI", None, &t).on_click(cx.listener(|this, _, _, cx| {
                            this.dialog = None;
                            this.go(Step::Roles, cx);
                        }))),
                ),
        };
        Some(ui::scrim("first-run-scrim", card, dismiss).into_any_element())
    }
}

fn link(id: &'static str, mark: &'static str, text: &'static str, url: &'static str, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(4.))
        .cursor_pointer()
        .hover(|this| this.opacity(0.8))
        .on_click(move |_, _, cx| cx.open_url(url))
        .child(ui::mark(mark, 14., t.text_muted))
        .child(div().text_size(px(12.)).text_color(t.text_muted).child(text))
}

impl Render for FirstRun {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let content = match self.step {
            _ if self.show_languages => div()
                .flex()
                .flex_col()
                .size_full()
                .child(div().flex_1().min_h_0().children(self.languages.iter().cloned()))
                .child(div().flex_none().px(px(24.)).pb(px(18.)).child(
                    ui::outline_btn("welcome-languages-back", "Return to setup", Some(IconName::ChevronLeft), &t).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.show_languages = false;
                            this.focus.focus(window, cx);
                            cx.notify();
                        },
                    )),
                ))
                .into_any_element(),
            Step::Project => self.render_welcome(cx),
            Step::Connect => {
                let content = self.render_connect(window, cx);
                self.render_page(
                    "Connect a model",
                    "Agents need at least one. Sign in with a subscription, use your own API key, or run models on this computer for free. You pay the provider directly; Dove adds nothing.",
                    580.,
                    content,
                    cx,
                )
            }
            Step::Roles => {
                let content = self.render_roles(window, cx);
                self.render_page(
                    "Who does what",
                    "Picked from what you connected. Change any of them now, later in Settings, or per flow.",
                    640.,
                    content,
                    cx,
                )
            }
            Step::Permissions => {
                let content = self.render_permissions(cx);
                self.render_page(
                    "Let Dove use your Mac",
                    "macOS asks you for each of these. All can wait until a feature needs them, and Settings › Permissions has the same rows.",
                    560.,
                    content,
                    cx,
                )
            }
        };
        div().id("first-run").track_focus(&self.focus).relative().size_full().bg(t.panel_bg).child(content).children(self.render_dialog(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_project_counts_its_own_files() {
        let root = std::env::temp_dir().join(format!("dove-count-{}", std::process::id()));
        for file in ["src/main.rs", "src/lib.rs", "README.md", ".git/HEAD", "target/debug/x", "node_modules/a/b.js"] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
        }
        assert_eq!(count_files(&root, usize::MAX), 3);
        assert_eq!(count_files(&root, 2), 2, "it stops at the limit");
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(thousands(1204), "1,204");
        assert_eq!(thousands(48_210_000), "48,210,000");
        assert_eq!(thousands(7), "7");
    }
}
