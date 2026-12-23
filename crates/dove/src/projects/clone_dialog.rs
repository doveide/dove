//! Clone from GitHub (frame 143986, and 145946's "Cloning" and "Clone
//! failed: no access"): a link, what the repository is (`gh repo view` for
//! GitHub, `git ls-remote` for any other host), where it goes, whether to
//! get the whole history; then the clone's real progress, and when git
//! can't get in, what it said and the ways in. The clone itself is the
//! shell's [`super::clone::CloneJob`]; the dialog asks for it with events.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::{clone::CloneError, model, ui};
use crate::theme::{Tokens, tokens, with_alpha};

/// What the dialog asks of the shell.
pub enum CloneDialogEvent {
    /// Clone `url` into `dest`.
    Clone { url: String, dest: PathBuf, full: bool },
    /// Stop the clone the dialog shows.
    Cancel(u64),
    /// Close the dialog (the clone, if one runs, goes on).
    Close,
    /// Open a terminal running `gh auth login`.
    SignIn,
}

/// What a link turned out to be.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    Nothing,
    Looking,
    Repo(RepoInfo),
}

/// A repository as the card shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RepoInfo {
    pub name: String,
    pub description: String,
    pub stars: Option<u64>,
    pub branch: Option<String>,
    /// Its size on the server, in KB (GitHub's `diskUsage`).
    pub size_kb: Option<u64>,
    pub language: Option<String>,
    pub public: Option<bool>,
}

/// Read `gh repo view --json …`'s answer.
pub fn parse_repo(json: &str) -> Option<RepoInfo> {
    let value: Value = serde_json::from_str(json).ok()?;
    Some(RepoInfo {
        name: value.get("nameWithOwner")?.as_str()?.to_string(),
        description: value.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
        stars: value.get("stargazerCount").and_then(Value::as_u64),
        branch: value.pointer("/defaultBranchRef/name").and_then(Value::as_str).map(str::to_string),
        size_kb: value.get("diskUsage").and_then(Value::as_u64),
        language: value.pointer("/primaryLanguage/name").and_then(Value::as_str).map(str::to_string),
        public: value.get("visibility").and_then(Value::as_str).map(|visibility| visibility.eq_ignore_ascii_case("public")),
    })
}

/// The default branch from `git ls-remote --symref <url> HEAD`.
pub fn parse_symref(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("ref: refs/heads/"))
        .map(|rest| rest.split_whitespace().next().unwrap_or(rest).to_string())
}

/// "12.4K", "980", "1.2M".
pub fn stars_label(stars: u64) -> String {
    match stars {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1_000_000.),
        n if n >= 1_000 => format!("{:.1}K", n as f64 / 1_000.),
        n => n.to_string(),
    }
}

/// Where clones go unless the user picks another place: `~/code`.
pub fn default_parent() -> PathBuf {
    dove_home::home_dir().map(|home| home.join("code")).unwrap_or_else(|| PathBuf::from("."))
}

/// Run a command for the card off the UI thread: its stdout, or `None`.
fn quiet_output(program: &Path, args: &[&str]) -> Option<String> {
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1");
    dove_os::spawn::quiet(&mut command);
    let output = command.output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// What the card says of `url`: GitHub's details through gh, else the
/// default branch git can see; `None` when neither reaches it.
fn look_up(url: &str) -> Option<RepoInfo> {
    if let Some(slug) = model::github_slug(url)
        && let Some(gh) = crate::panes::flow::gh::program()
        && let Some(json) = quiet_output(
            &gh,
            &[
                "repo",
                "view",
                &slug,
                "--json",
                "nameWithOwner,description,stargazerCount,defaultBranchRef,diskUsage,primaryLanguage,visibility",
            ],
        )
        && let Some(info) = parse_repo(&json)
    {
        return Some(info);
    }
    let git = dove_os::paths::find_program("git")?;
    let branch = parse_symref(&quiet_output(&git, &["ls-remote", "--symref", url, "HEAD"])?);
    let name = model::github_slug(url).or_else(|| model::repo_name(url)).unwrap_or_else(|| url.to_string());
    Some(RepoInfo { name, branch, ..RepoInfo::default() })
}

pub struct CloneDialog {
    link: Entity<InputState>,
    parent: PathBuf,
    full: bool,
    found: Found,
    lookup: Option<Task<()>>,
    /// The clone this dialog started, while it runs.
    pub job: Option<u64>,
    /// How the last clone failed, and the link it was for.
    pub failure: Option<(CloneError, String)>,
    /// In the first launch: "Keep setting up" moves on while it clones.
    first_launch: bool,
    focus: FocusHandle,
    _events: Subscription,
}

impl EventEmitter<CloneDialogEvent> for CloneDialog {}

impl CloneDialog {
    pub fn new(url: Option<String>, first_launch: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let link = cx.new(|cx| InputState::new(window, cx).placeholder("https://github.com/owner/repo"));
        if let Some(url) = &url {
            link.update(cx, |field, cx| field.set_value(url.clone(), window, cx));
        }
        link.update(cx, |field, cx| field.focus(window, cx));
        let events = cx.subscribe_in(&link, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => this.link_changed(cx),
            InputEvent::PressEnter { .. } => this.clone_now(window, cx),
            _ => {}
        });
        let mut this = Self {
            link,
            parent: default_parent(),
            full: false,
            found: Found::Nothing,
            lookup: None,
            job: None,
            failure: None,
            first_launch,
            focus: cx.focus_handle(),
            _events: events,
        };
        if url.is_some() {
            this.link_changed(cx);
        }
        this
    }

    fn url(&self, cx: &App) -> String {
        model::clone_url(self.link.read(cx).value().trim())
    }

    /// Look the link up after a pause in typing.
    fn link_changed(&mut self, cx: &mut Context<Self>) {
        let url = self.url(cx);
        if !model::is_git_url(&url) && !Path::new(&url).is_dir() {
            self.found = Found::Nothing;
            self.lookup = None;
            cx.notify();
            return;
        }
        self.found = Found::Looking;
        self.lookup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let lookup_url = url.clone();
            let info = cx.background_executor().spawn(async move { look_up(&lookup_url) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.url(cx) == url {
                    this.found = info.map_or(Found::Nothing, Found::Repo);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn name(&self, cx: &App) -> String {
        model::repo_name(&self.url(cx)).unwrap_or_else(|| "repo".into())
    }

    fn clone_now(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let url = self.url(cx);
        if url.is_empty() || self.job.is_some() {
            return;
        }
        let dest = self.parent.join(self.name(cx));
        self.failure = None;
        cx.emit(CloneDialogEvent::Clone { url, dest, full: self.full });
    }

    fn pick_parent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Save the clone in".into()),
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

    /// The clone failed: show what git said over the form again.
    pub fn failed(&mut self, error: CloneError, cx: &mut Context<Self>) {
        self.job = None;
        let url = self.url(cx);
        self.failure = Some((error, url));
        cx.notify();
    }

    fn use_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ssh) = model::ssh_link(&self.url(cx)) {
            self.link.update(cx, |field, cx| field.set_value(ssh, window, cx));
            self.failure = None;
            self.link_changed(cx);
        }
    }

    fn render_form(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let url = self.url(cx);
        let failure = self.failure.as_ref().filter(|(_, for_url)| *for_url == url);
        let valid = model::is_git_url(&url) || Path::new(&url).is_dir();
        let focused = self.link.read(cx).focus_handle(cx).is_focused(window);
        let name = self.name(cx);
        let close = cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(CloneDialogEvent::Close));
        let link = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(ui::field_label("Link", &t))
            .child(
                ui::field_frame(focused, failure.is_some(), &t)
                    .child(div().flex_1().min_w_0().child(Input::new(&self.link).appearance(false).px_0().py_0().text_size(px(12.5))))
                    .when(valid && failure.is_none(), |this| {
                        this.child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green))
                    }),
            )
            .when(failure.is_none(), |this| {
                this.child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(16.))
                        .text_color(t.text_muted)
                        .child("Any git link works: GitHub, GitLab, or your own server. SSH links too."),
                )
            });
        let body = ui::body().child(link);
        let body = match failure {
            Some((error, _)) => body.child(self.render_failure(error, &url, &t, cx)),
            None => body
                .children(self.render_card(&t))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(ui::field_label("Save to", &t))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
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
                                                .child(self.parent.join(&name).display().to_string()),
                                        ),
                                )
                                .child(
                                    ui::outline_btn("clone-change", "Change…", None, &t)
                                        .on_click(cx.listener(|this, _, window, cx| this.pick_parent(window, cx))),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(t.text_muted)
                                .child(format!("A new folder named {name} is made here.")),
                        ),
                )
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
                                .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child("Get the full history"))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .line_height(px(16.))
                                        .text_color(t.text_muted)
                                        .child("Off is faster: only recent history. Dove gets the rest when you look at older commits."),
                                ),
                        )
                        .child(crate::pages::settings::kit::toggle("clone-full", self.full, &t, {
                            let this = cx.entity().downgrade();
                            move |on, _, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.full = on;
                                    cx.notify();
                                });
                            }
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(7.))
                        .py(px(8.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .bg(with_alpha(t.blue, 0x12))
                        .child(Icon::new(IconName::Key).size(px(15.)).text_color(t.blue))
                        .child(div().flex_1().min_w_0().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_secondary).child(
                            "Private repos work if git on this computer can already reach them. Dove doesn't ask for your GitHub password.",
                        )),
                ),
        };
        let foot = ui::foot(&t)
            .child(ui::foot_note(if failure.is_some() { "" } else { "Opens when done" }, &t).text_size(px(12.)).line_height(px(15.)))
            .child(ui::outline_btn("clone-cancel", "Cancel", None, &t).on_click(close))
            .child(
                match failure {
                    Some(_) => ui::blue_btn("clone-again", "Try again", Some(IconName::RefreshCw), &t),
                    None => ui::blue_btn("clone-go", "Clone", Some(IconName::ArrowDown), &t),
                }
                .when(!valid, |this| this.opacity(0.5))
                .on_click(cx.listener(|this, _, window, cx| this.clone_now(window, cx))),
            );
        ui::card("clone-dialog", if failure.is_some() { 520. } else { 560. }, &t)
            .child(ui::head(
                Some(ui::mark(ui::GITHUB_MARK, 14., t.text).into_any_element()),
                "Clone from GitHub",
                closer(cx.entity().downgrade()),
                &t,
            ))
            .child(body)
            .child(foot)
            .into_any_element()
    }

    fn render_card(&self, t: &Tokens) -> Option<AnyElement> {
        let info = match &self.found {
            Found::Repo(info) => info,
            Found::Looking => {
                return Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(crate::kit::spinner(13., t.text_muted))
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child("Looking the repo up…"))
                        .into_any_element(),
                );
            }
            Found::Nothing => return None,
        };
        let meta = |icon: AnyElement, text: String| {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(icon)
                .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(text))
        };
        let language_dot = |language: &str| match language {
            "Rust" => t.syntax.number,
            "TypeScript" | "Go" | "C++" | "C" => t.blue,
            "JavaScript" => t.yellow,
            "Python" => t.teal,
            _ => t.text_muted,
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .pt(px(12.))
                .pb(px(12.))
                .pl(px(12.))
                .pr(px(14.))
                .rounded(px(10.))
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.border_subtle)
                .child(ui::tile(36., 8., with_alpha(t.text, 0x2e), ui::mark(ui::GITHUB_MARK, 14., t.text)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .line_height(px(16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(info.name.clone()),
                        )
                        .when(!info.description.is_empty(), |this| {
                            this.child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .line_height(px(15.))
                                    .text_color(t.text_muted)
                                    .child(info.description.clone()),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .pt(px(2.))
                                .when_some(info.stars, |this, stars| {
                                    this.child(meta(ui::mark(ui::STAR, 14., t.yellow).into_any_element(), stars_label(stars)))
                                })
                                .when_some(info.branch.clone(), |this, branch| {
                                    this.child(meta(
                                        Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_muted).into_any_element(),
                                        branch,
                                    ))
                                })
                                .when_some(info.size_kb, |this, kb| {
                                    this.child(meta(
                                        Icon::new(IconName::FolderOpen).size(px(14.)).text_color(t.text_muted).into_any_element(),
                                        format!("about {}", model::human_size(kb * 1024)),
                                    ))
                                })
                                .when_some(info.language.clone(), |this, language| {
                                    this.child(meta(
                                        div().size(px(8.)).rounded_full().bg(language_dot(&language)).into_any_element(),
                                        language,
                                    ))
                                })
                                .when_some(info.public, |this, public| {
                                    let (word, hue) = if public { ("Public", t.green) } else { ("Private", t.yellow) };
                                    this.child(
                                        div()
                                            .px(px(6.))
                                            .rounded(px(4.))
                                            .bg(with_alpha(hue, 0x1f))
                                            .text_size(px(11.))
                                            .line_height(px(13.))
                                            .text_color(hue)
                                            .child(word),
                                    )
                                }),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_failure(&self, error: &CloneError, url: &str, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let failure = model::classify_failure(&error.said);
        let (title, plain) = match &failure {
            model::CloneFailure::NoAccess => (
                "Git couldn't get into this repo".to_string(),
                "It's private and this computer isn't signed in to it, or the link is wrong.".to_string(),
            ),
            model::CloneFailure::Unreachable(host) if !host.is_empty() => {
                (format!("Git couldn't reach {host}"), "This computer may be offline, or the host name is wrong.".to_string())
            }
            model::CloneFailure::Unreachable(_) => {
                ("Git couldn't reach the server".to_string(), "This computer may be offline, or the host name is wrong.".to_string())
            }
            model::CloneFailure::Exists => {
                ("That folder is already there".to_string(), "Pick another place with Change…, or remove the folder.".to_string())
            }
            model::CloneFailure::Other => ("Git couldn't clone this repo".to_string(), "This is what git said:".to_string()),
        };
        let ways = (failure == model::CloneFailure::NoAccess).then(|| {
            let ssh = model::ssh_link(url);
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(ui::field_label("Ways in", t))
                .when(ssh.is_some(), |this| {
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(Icon::new(IconName::Key).size(px(15.)).text_color(t.text_secondary))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.5))
                                    .text_color(t.text)
                                    .child("Use the SSH link if your SSH key is on GitHub"),
                            )
                            .child(
                                ui::outline_btn("clone-ssh", "Use SSH link", None, t)
                                    .on_click(cx.listener(|this, _, window, cx| this.use_ssh(window, cx))),
                            ),
                    )
                })
                .when(crate::panes::flow::gh::program().is_some(), |this| {
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(Icon::new(IconName::Terminal).size(px(13.)).text_color(t.text_secondary))
                            .child(div().text_size(px(12.5)).text_color(t.text).child("Sign git in with"))
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(t.shade(0x4d))
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.5))
                                    .text_color(t.text)
                                    .child("gh auth login"),
                            )
                            .child(div().flex_1())
                            .child(
                                ui::outline_btn("clone-terminal", "Open terminal", None, t)
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CloneDialogEvent::SignIn))),
                            ),
                    )
                })
        });
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .pt(px(10.))
                    .pb(px(10.))
                    .px(px(12.))
                    .rounded(px(9.))
                    .bg(with_alpha(t.red, 0x14))
                    .border_1()
                    .border_color(with_alpha(t.red, 0x59))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .line_height(px(17.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(title),
                            ),
                    )
                    .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(plain))
                    .child(
                        div()
                            .py(px(5.))
                            .px(px(8.))
                            .rounded(px(6.))
                            .bg(t.shade(0x40))
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .line_height(px(16.))
                            .text_color(t.red.blend(with_alpha(t.text, 0x99)))
                            .child(error.said.clone()),
                    ),
            )
            .children(ways)
            .into_any_element()
    }

    fn render_progress(&self, id: u64, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let lines = crate::projects::clone_lines(id, cx);
        let title = lines.as_ref().map_or_else(|| "Cloning".to_string(), |lines| format!("Cloning {}", lines.0));
        let (phase, percent, amounts, left) =
            lines.map_or(("Asking for files", 0, None, None), |(_, phase, percent, amounts, left)| (phase, percent, amounts, left));
        ui::card("clone-progress", 480., &t)
            .child(ui::head(Some(ui::mark(ui::GITHUB_MARK, 14., t.text).into_any_element()), title, closer(cx.entity().downgrade()), &t))
            .child(
                ui::body()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(div().flex_1().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(phase))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .line_height(px(15.))
                                            .text_color(t.text_secondary)
                                            .child(format!("{percent}%")),
                                    ),
                            )
                            .child(ui::progress_bar(percent as f32 / 100., &t))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .line_height(px(14.))
                                    .text_color(t.text_muted)
                                    .child(div().flex_1().child(amounts.unwrap_or_default()))
                                    .children(left),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .py(px(8.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .bg(t.surface_subtle)
                            .child(Icon::new(IconName::Lightbulb).size(px(14.)).text_color(t.yellow))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(15.))
                                    .text_color(t.text_secondary)
                                    .child("You can keep going. Dove opens it when it's done."),
                            ),
                    ),
            )
            .child(
                ui::foot(&t)
                    .child(div().flex_1())
                    .child(
                        ui::outline_btn("clone-stop", "Cancel", None, &t)
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(CloneDialogEvent::Cancel(id)))),
                    )
                    .child(
                        ui::blue_btn(
                            "clone-keep",
                            if self.first_launch { "Keep setting up" } else { "Keep working" },
                            Some(IconName::ArrowRight),
                            &t,
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(CloneDialogEvent::Close))),
                    ),
            )
            .into_any_element()
    }
}

/// The ×: close the dialog (a clone it started goes on).
fn closer(this: WeakEntity<CloneDialog>) -> impl Fn(&mut Window, &mut App) + 'static {
    move |_, cx| {
        let _ = this.update(cx, |_, cx| cx.emit(CloneDialogEvent::Close));
    }
}

impl Focusable for CloneDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CloneDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.job {
            Some(id) => self.render_progress(id, cx),
            None => self.render_form(window, cx),
        };
        div().track_focus(&self.focus).child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn gh_says_what_the_repo_is() {
        let json = r#"{"nameWithOwner":"dove-ide/dove","description":"An open-source code editor","stargazerCount":12400,
            "defaultBranchRef":{"name":"main"},"diskUsage":188416,"primaryLanguage":{"name":"Rust"},"visibility":"PUBLIC"}"#;
        let info = parse_repo(json).unwrap();
        assert_eq!(info.name, "dove-ide/dove");
        assert_eq!(
            (info.stars, info.branch.as_deref(), info.language.as_deref(), info.public),
            (Some(12400), Some("main"), Some("Rust"), Some(true))
        );
        assert_eq!(model::human_size(info.size_kb.unwrap() * 1024), "184 MB");
        // An empty repository has no branch or language yet.
        let bare = parse_repo(r#"{"nameWithOwner":"a/b","defaultBranchRef":null,"primaryLanguage":null,"visibility":"PRIVATE"}"#).unwrap();
        assert_eq!((bare.branch, bare.language, bare.public), (None, None, Some(false)));
        assert!(parse_repo("not json").is_none());
    }

    #[test]
    fn ls_remote_names_the_default_branch() {
        assert_eq!(parse_symref("ref: refs/heads/trunk\tHEAD\n3f2a…\tHEAD\n").as_deref(), Some("trunk"));
        assert_eq!(parse_symref("3f2a…\tHEAD\n"), None);
        assert_eq!(stars_label(12_400), "12.4K");
        assert_eq!(stars_label(980), "980");
        assert_eq!(stars_label(2_500_000), "2.5M");
    }
}
