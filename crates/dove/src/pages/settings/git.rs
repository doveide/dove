//! Settings › Git and GitHub (frame "Dove IDE · Settings · Git and GitHub").
//!
//! Who you are in commits, the branch new projects start on and signing
//! commits are git's own global settings (`git config --global`, read and
//! written through `dove_git::config`), so git in a terminal agrees with
//! dove; their rows draw themselves from [`GitState`], read off the UI
//! thread. The GitHub account is whoever `gh` is signed in as
//! (`github::account`). The rest are dove's settings, read where they act:
//! the Changes view's pull, push, "Write it" and pull requests, and the
//! fetch every few minutes (`pages::changes::auto_fetch`).

use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::rows;
use crate::kit;
use crate::{
    github::account::{self, Account},
    settings::{
        registry::{Choice, Control, Def, Page, PageDef, Setting},
        store::{self, RowCx},
    },
    theme::{Tokens, tokens},
};

pub const PAGE: PageDef = PageDef {
    id: Page::Git,
    title: "Git and GitHub",
    subtitle: "Who you are in commits, GitHub, and how pulling and committing work.",
    icon: IconName::GitBranch,
    settings: SETTINGS,
};

const PULL: &[Choice] = &[Choice::new(Def::Str("merge"), "Merge"), Choice::new(Def::Str("rebase"), "Rebase")];

const FETCH: &[Choice] = &[
    Choice::new(Def::Int(0), "Never").desc("Only when you press Fetch."),
    Choice::new(Def::Int(1), "Every minute"),
    Choice::new(Def::Int(5), "Every 5 minutes"),
    Choice::new(Def::Int(15), "Every 15 minutes"),
    Choice::new(Def::Int(30), "Every 30 minutes"),
    Choice::new(Def::Int(60), "Every hour"),
];

const STYLES: &[Choice] = &[
    Choice::new(Def::Str("summary_details"), "Short summary, then details")
        .desc("A summary line under 60 characters, then a sentence or two on what changed and why."),
    Choice::new(Def::Str("summary"), "Short summary only").desc("One line under 60 characters."),
    Choice::new(Def::Str("conventional"), "Conventional Commits").desc("feat:, fix: and the like with a scope, then the details."),
];

pub const SETTINGS: &[Setting] = &[
    Setting::new("git.user_name", Page::Git, "You", "Name", Def::Null, Control::Block(name_row))
        .desc("Shown on your commits.")
        .words("user.name author identity who"),
    Setting::new("git.user_email", Page::Git, "You", "Email", Def::Null, Control::Block(email_row))
        .words("user.email author identity mail"),
    Setting::new("github.account", Page::Git, "GitHub", "GitHub account", Def::Null, Control::Block(account_row))
        .words("sign in sign out log in log out gh login signed"),
    Setting::new("git.show_pull_requests", Page::Git, "GitHub", "Show pull requests in Changes", Def::Bool(true), Control::Toggle)
        .words("pr prs reviews")
        .project(),
    Setting::new("git.pull", Page::Git, "Pulling and pushing", "When pulling", Def::Str("merge"), Control::Segmented(PULL))
        .desc("Rebase keeps history in a straight line.")
        .words("pull merge rebase")
        .project(),
    Setting::new("git.pull_ask", Page::Git, "Pulling and pushing", "Ask when both sides moved", Def::Bool(true), Control::Toggle)
        .desc("Before a pull that has to merge or rebase, Dove asks which; off, it does what When pulling says.")
        .words("pull diverged ask rebase merge always do this")
        .project(),
    Setting::new(
        "git.fetch_minutes",
        Page::Git,
        "Pulling and pushing",
        "Check GitHub for new commits",
        Def::Int(5),
        Control::Select(FETCH),
    )
    .words("fetch auto fetch remote incoming interval")
    .project(),
    Setting::new("git.push_after_commit", Page::Git, "Pulling and pushing", "Push after committing", Def::Bool(false), Control::Toggle)
        .words("push automatically")
        .project(),
    Setting::new(
        "git.ai_message_style",
        Page::Git,
        "Committing",
        "Messages AI writes",
        Def::Str("summary_details"),
        Control::Select(STYLES),
    )
    .words("commit message write it ai style conventional")
    .project(),
    Setting::new("git.sign_commits", Page::Git, "Committing", "Sign commits", Def::Null, Control::Block(sign_row))
        .desc("Uses the GPG key git already signs with, or else your SSH key.")
        .words("gpg ssh signature verified signing"),
    Setting::new("git.default_branch", Page::Git, "Committing", "Default branch for new projects", Def::Null, Control::Block(branch_row))
        .words("init main master trunk defaultBranch"),
    Setting::new("git.blame_line", Page::Git, "Blame", "Blame on the current line", Def::Bool(false), Control::Toggle)
        .desc("A quiet note at the end of the line you're on. Hover for the commit. Ctrl Alt B shows who changed every line.")
        .words("blame annotate who changed current line gitlens author"),
];

/// How Pull brings the remote's commits into `root`'s branch.
pub fn pull_mode(root: &Path) -> dove_git::sync::PullMode {
    match store::get::<String>("git.pull", Some(root)).as_str() {
        "rebase" => dove_git::sync::PullMode::Rebase,
        _ => dove_git::sync::PullMode::Merge,
    }
}

/// Whether a pull in `root` asks how, when both sides moved.
pub fn pull_asks(root: &Path) -> bool {
    store::get("git.pull_ask", Some(root))
}

/// How often `root` is fetched by itself, in minutes; 0: never.
pub fn fetch_minutes(root: &Path) -> u64 {
    store::get("git.fetch_minutes", Some(root))
}

/// Whether committing in `root` pushes right after.
pub fn push_after_commit(root: &Path) -> bool {
    store::get("git.push_after_commit", Some(root))
}

/// Whether the Changes view of `root` shows the pull requests.
pub fn show_pull_requests(root: &Path) -> bool {
    store::get("git.show_pull_requests", Some(root))
}

/// Whether the line you're on carries who last changed it.
pub fn blame_line(root: &Path) -> bool {
    store::get("git.blame_line", Some(root))
}

/// The style of the commit messages AI writes in `root`.
pub fn message_style(root: &Path) -> String {
    store::get("git.ai_message_style", Some(root))
}

/// git's global settings as last read.
#[derive(Clone, Debug, Default)]
struct GitConfig {
    name: String,
    email: String,
    signing: bool,
    /// `init.defaultBranch`, when set.
    default_branch: Option<String>,
}

/// What the page's own rows show: git's settings, the GitHub account, and
/// why a value was refused (by row id).
#[derive(Default)]
struct GitState {
    config: Option<GitConfig>,
    account: Option<(Account, usize)>,
    read_at: Option<Instant>,
    reading: bool,
    signing_out: bool,
    errors: HashMap<&'static str, String>,
}

impl Global for GitState {}

/// Read again when the page shows after this long (the user may have changed
/// git's settings in a terminal meanwhile).
const STALE: Duration = Duration::from_secs(20);

/// Read git's settings and the account, off the UI thread, unless they are
/// fresh or being read.
fn ensure_read(cx: &mut App) {
    let state = cx.default_global::<GitState>();
    if state.reading || state.read_at.is_some_and(|at| at.elapsed() < STALE) {
        return;
    }
    state.reading = true;
    refresh(cx);
}

fn refresh(cx: &mut App) {
    let roots = crate::projects::open_roots(cx);
    let job = cx.background_executor().spawn(async move {
        let config = GitConfig {
            name: dove_git::config::global("user.name").unwrap_or_default(),
            email: dove_git::config::global("user.email").unwrap_or_default(),
            signing: dove_git::config::signing(),
            default_branch: dove_git::config::global("init.defaultBranch"),
        };
        let account = account::status();
        let on_github = roots.iter().filter(|root| dove_git::config::on_github(root)).count();
        (config, account, on_github)
    });
    cx.spawn(async move |cx| {
        let (config, account, on_github) = job.await;
        cx.update(|cx| {
            let state = cx.default_global::<GitState>();
            state.config = Some(config);
            state.account = Some((account, on_github));
            state.read_at = Some(Instant::now());
            state.reading = false;
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Change git's global settings off the UI thread with `change`; an error
/// shows under row `id`, else the rows are read again.
fn write(id: &'static str, change: impl FnOnce() -> anyhow::Result<()> + Send + 'static, cx: &mut App) {
    let job = cx.background_executor().spawn(async move { change().map_err(|error| format!("{error:#}")) });
    cx.spawn(async move |cx| {
        let result = job.await;
        cx.update(|cx| {
            let state = cx.default_global::<GitState>();
            match result {
                Ok(()) => {
                    state.errors.remove(id);
                }
                Err(error) => {
                    state.errors.insert(id, error);
                }
            }
            state.reading = true;
            refresh(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

fn config(cx: &mut App) -> Option<GitConfig> {
    ensure_read(cx);
    cx.default_global::<GitState>().config.clone()
}

fn error(id: &str, cx: &App) -> Option<String> {
    cx.try_global::<GitState>().and_then(|state| state.errors.get(id).cloned())
}

fn set_error(id: &'static str, error: Option<String>, cx: &mut App) {
    let state = cx.default_global::<GitState>();
    match error {
        Some(error) => state.errors.insert(id, error),
        None => state.errors.remove(id),
    };
    cx.refresh_windows();
}

/// Why a value was refused, in red under the row's label.
fn refused(text: String, t: &Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.red).child(text))
}

/// The text column of a row: the label line, then a description or why a
/// value was refused.
fn text(label: Div, description: Option<AnyElement>) -> Div {
    div().flex().flex_col().gap(px(3.)).child(label).children(description)
}

/// A git change to make off the UI thread.
type Change = Box<dyn FnOnce() -> anyhow::Result<()> + Send>;

/// Checks what was typed into a field and makes the change it asks for.
type Save = fn(String) -> Result<Change, String>;

/// A field holding one of git's settings: it saves on Enter and when left.
struct GitField {
    input: Entity<InputState>,
    /// The value it was last filled with (not refilled while it is typed in).
    shown: Option<String>,
    _events: Subscription,
}

/// The field for `id`, showing `value`; `save` checks and writes what was
/// typed (an error keeps the field as typed and says why under the row).
fn field(id: &'static str, value: &str, width: f32, save: Save, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let state = window.use_keyed_state(ElementId::Name(format!("git-field-{id}").into()), cx, move |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx));
        let events = cx.subscribe_in(&input, window, move |this: &mut GitField, input, event: &InputEvent, _, cx| {
            if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                return;
            }
            let typed = input.read(cx).value().trim().to_string();
            if this.shown.as_deref() == Some(typed.as_str()) {
                set_error(id, None, cx);
                return;
            }
            match save(typed.clone()) {
                Ok(change) => {
                    this.shown = Some(typed);
                    set_error(id, None, cx);
                    write(id, change, cx);
                }
                Err(problem) => set_error(id, Some(problem), cx),
            }
        });
        GitField { input, shown: None, _events: events }
    });
    let input = state.read(cx).input.clone();
    if !input.read(cx).focus_handle(cx).is_focused(window) && state.read(cx).shown.as_deref() != Some(value) && error(id, cx).is_none() {
        let text = value.to_string();
        input.update(cx, |input, cx| input.set_value(text.clone(), window, cx));
        state.update(cx, |state, _| state.shown = Some(text));
    }
    div()
        .flex_none()
        .w(px(width))
        .h(px(28.))
        .flex()
        .items_center()
        .px(px(10.))
        .rounded(px(6.))
        .bg(t.input_bg)
        .border_1()
        .border_color(t.border_default)
        .child(div().flex_1().min_w_0().child(Input::new(&input).appearance(false).px_0().py_0().text_size(px(12.5))))
        .into_any_element()
}

fn save_name(name: String) -> Result<Change, String> {
    if name.is_empty() {
        return Err("Commits need a name.".into());
    }
    Ok(Box::new(move || dove_git::config::set_global("user.name", &name)))
}

fn save_email(email: String) -> Result<Change, String> {
    if !dove_git::config::valid_email(&email) {
        return Err("That doesn't look like an email address.".into());
    }
    Ok(Box::new(move || dove_git::config::set_global("user.email", &email)))
}

fn save_branch(name: String) -> Result<Change, String> {
    if let Some(problem) = dove_git::config::branch_name_problem(&name) {
        return Err(problem.into());
    }
    Ok(Box::new(move || dove_git::config::set_default_branch(&name)))
}

/// A row of a git setting with a field: label, description or refusal.
fn field_row(row: &RowCx, value: Option<String>, dot: bool, width: f32, save: Save, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let id = row.setting.id;
    let label = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .when(dot, |this| this.child(rows::changed_dot(&t)))
        .child(kit::label(row.setting.label, &t));
    let under = match error(id, cx) {
        Some(problem) => Some(refused(problem, &t).into_any_element()),
        None => (!row.setting.description.is_empty()).then(|| kit::description(row.setting.description, &t).into_any_element()),
    };
    let control = match value {
        Some(value) => field(id, &value, width, save, window, cx),
        None => kit_loading(width, &t),
    };
    kit::row(text(label, under), Some(control)).into_any_element()
}

/// A field's place while git's settings are read.
fn kit_loading(width: f32, t: &Tokens) -> AnyElement {
    div().flex_none().w(px(width)).h(px(28.)).rounded(px(6.)).bg(t.surface_step(0.027)).into_any_element()
}

fn name_row(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let value = config(cx).map(|config| config.name);
    field_row(row, value, false, 220., save_name, window, cx)
}

fn email_row(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let value = config(cx).map(|config| config.email);
    field_row(row, value, false, 220., save_email, window, cx)
}

fn branch_row(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let config = config(cx);
    let changed = config
        .as_ref()
        .and_then(|config| config.default_branch.as_deref())
        .is_some_and(|branch| branch != dove_git::config::DEFAULT_BRANCH);
    let value = config.map(|config| config.default_branch.unwrap_or_else(|| dove_git::config::DEFAULT_BRANCH.to_string()));
    field_row(row, value, changed, 120., save_branch, window, cx)
}

fn sign_row(row: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let on = config(cx).is_some_and(|config| config.signing);
    let id = row.setting.id;
    let label =
        div().flex().items_center().gap(px(6.)).when(on, |this| this.child(rows::changed_dot(&t))).child(kit::label(row.setting.label, &t));
    let under = match error(id, cx) {
        Some(problem) => refused(problem, &t),
        None => kit::description(row.setting.description, &t),
    };
    let toggle = kit::toggle("git-sign-commits", on, &t, move |on, _, cx| {
        if let Some(config) = cx.default_global::<GitState>().config.as_mut() {
            config.signing = on;
        }
        write(id, move || if on { dove_git::config::sign_with_ssh().map(drop) } else { dove_git::config::stop_signing() }, cx);
    });
    kit::row(text(label, Some(under.into_any_element())), Some(toggle.into_any_element())).into_any_element()
}

fn account_row(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let _ = window;
    ensure_read(cx);
    let t = tokens(cx);
    let id = row.setting.id;
    let state = cx.default_global::<GitState>();
    let signing_out = state.signing_out;
    let account = state.account.clone();
    let label = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(Icon::new(IconName::GitPullRequest).size(px(12.)).text_color(t.text))
        .child(kit::label(row.setting.label, &t));
    let line = |words: String, color: Hsla| div().text_size(px(12.)).line_height(px(15.)).text_color(color).child(words).into_any_element();
    let (under, button): (AnyElement, Option<AnyElement>) = match account {
        None => (line("Checking…".into(), t.text_muted), None),
        Some((Account::Missing, _)) => (
            line("Needs the GitHub CLI (gh). Install it from cli.github.com.".into(), t.text_muted),
            Some(kit::outline_button("github-install", "Get gh", &t, |_, cx| cx.open_url("https://cli.github.com")).into_any_element()),
        ),
        Some((Account::SignedOut, _)) => (
            line("Not signed in. Sign in to see pull requests in Changes.".into(), t.text_muted),
            Some(
                kit::outline_button("github-sign-in", "Sign in", &t, |window, cx| {
                    window.dispatch_action(Box::new(crate::actions::SignInToGitHub), cx);
                    // Read again once the terminal's sign-in had time.
                    cx.default_global::<GitState>().read_at = None;
                })
                .into_any_element(),
            ),
        ),
        Some((Account::SignedIn { login, private_repos }, on_github)) => {
            let words = format!("Signed in as {login} · {}", account::reach(private_repos, on_github));
            let button = if signing_out {
                div().text_size(px(12.)).text_color(t.text_muted).child("Signing out…").into_any_element()
            } else {
                kit::outline_button("github-sign-out", "Sign out", &t, move |_, cx| sign_out(login.clone(), cx)).into_any_element()
            };
            (line(words, t.green), Some(button))
        }
    };
    let under = match error(id, cx) {
        Some(problem) => refused(problem, &t).into_any_element(),
        None => under,
    };
    kit::row(text(label, Some(under)), button).into_any_element()
}

fn sign_out(login: String, cx: &mut App) {
    cx.default_global::<GitState>().signing_out = true;
    cx.refresh_windows();
    let job = cx.background_executor().spawn(async move { account::sign_out(&login) });
    cx.spawn(async move |cx| {
        let result = job.await;
        cx.update(|cx| {
            let state = cx.default_global::<GitState>();
            state.signing_out = false;
            match result {
                Ok(()) => {
                    state.errors.remove("github.account");
                    state.account = Some((Account::SignedOut, 0));
                }
                Err(error) => {
                    state.errors.insert("github.account", error);
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn refused_values_never_reach_git() {
        assert!(save_name(String::new()).is_err());
        assert!(save_email("sz.example.com".into()).is_err());
        assert!(save_email("sz@example.com".into()).is_ok());
        assert!(save_branch("my branch".into()).is_err());
        assert!(save_branch("trunk".into()).is_ok());
    }

    #[test]
    fn every_fetch_choice_is_minutes_the_loop_understands() {
        for choice in FETCH {
            let Def::Int(minutes) = choice.value else { panic!("{} is not minutes", choice.label) };
            assert!((0..=60).contains(&minutes));
        }
        for style in STYLES {
            let Def::Str(id) = style.value else { panic!() };
            let prompt = crate::pages::changes::ai::commit_system(id);
            assert!(id == "summary_details" || prompt != crate::pages::changes::ai::COMMIT_SYSTEM, "{id} has its own instructions");
        }
    }
}
