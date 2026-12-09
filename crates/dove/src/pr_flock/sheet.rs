//! The Open pull request sheet (`design/app/pr-3-flock.png`, right): From
//! and Into branch selects, the title, the description (written by Flock
//! from the run when the sheet opens after one, else from the branch's
//! commits), Open as draft, reviewers from the repository's collaborators,
//! and Open PR ↵, which pushes the branch and opens the PR through `gh` as
//! the Flow board does. Without `gh`, a sign-in or a GitHub remote there is
//! no sheet: a notice says what is missing.
//!
//! Every window has one [`PrSheet`] (a `Root` plugin, see [`super::init`]);
//! it draws nothing while closed.

use std::{path::PathBuf, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::base::{Root, RootPlugin};
use gpui_kit::component::{
    Icon,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Enter, Escape, Input, InputState, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::describe::{self, RunFacts};
use crate::{
    motion,
    panes::flow::{gh, git},
    project::NoticeLevel,
    theme::{Tokens, tokens},
    workspace::notify,
};

actions!(
    dove_pr_sheet,
    [
        /// Close the sheet without opening a PR.
        Dismiss,
    ]
);

/// The sheet's key context.
const CONTEXT: &str = "DovePrSheet";
const WIDTH: f32 = 860.;
/// Space kept between the sheet and the window's edges.
const EDGE: f32 = 16.;
const PAD: f32 = 24.;
const FIELD_H: f32 = 34.;
const FADE_IN: Duration = Duration::from_millis(160);
const FADE_OUT: Duration = Duration::from_millis(110);
/// How far the sheet rises as it appears.
const RISE: f32 = 10.;
const TOGGLE_W: f32 = 30.;
const TOGGLE_H: f32 = 18.;
const KNOB: f32 = 14.;

pub(super) fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", Dismiss, Some(CONTEXT))]);
    Root::register_plugin::<PrSheet>(cx, PrSheet::new);
}

/// What the sheet starts from, read in the background.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    pub root: PathBuf,
    /// Local branches, the default one first.
    pub branches: Vec<String>,
    pub from: String,
    pub into: String,
    pub remote: String,
    /// Who can be asked to review.
    pub collaborators: Vec<String>,
    /// The subjects of the commits `from` adds to `into`, newest first.
    pub commits: Vec<String>,
}

/// Read what the sheet needs in `root`, or say why there is no sheet.
/// Blocking: git and `gh`.
pub fn start(root: PathBuf) -> Result<Start, String> {
    let status = gh::status(&root);
    let (login, repo) = match &status {
        gh::GhStatus::Missing => return Err("Opening a pull request needs the GitHub CLI (gh). Install it from cli.github.com.".into()),
        gh::GhStatus::SignedOut => return Err("gh isn't signed in to GitHub. Run `gh auth login`, then try again.".into()),
        gh::GhStatus::Ready { repo: None, .. } => {
            return Err("This project has no GitHub remote, so there is nowhere to open a pull request.".into());
        }
        gh::GhStatus::Ready { login, repo: Some(repo) } => (login.clone(), repo.clone()),
    };
    let local = git::load(&root, repo.default_branch.as_deref()).map_err(|err| format!("Reading the repository failed: {err:#}"))?;
    let Some(remote) = local.remote.clone() else {
        return Err("This repository has no remote to push the branch to.".into());
    };
    let Some(from) = local.current.clone() else {
        return Err("No branch is checked out (detached HEAD): switch to the branch to open a pull request for.".into());
    };
    let mut branches = vec![local.default_branch.clone()];
    branches.extend(local.branches.iter().map(|branch| branch.name.clone()).filter(|name| *name != local.default_branch));
    let into = local.default_branch.clone();
    let commits = git::commits(&root, &into, &from, 20).into_iter().map(|commit| commit.subject).collect();
    let collaborators = gh::collaborators(&root, &repo.name_with_owner, &login);
    Ok(Start { root, branches, from, into, remote, collaborators, commits })
}

/// Open the sheet over `window` for the project at `root`, its description
/// written from `run` when given. Reads the repository first; a notice
/// instead when there is no `gh`, sign-in or remote.
pub fn open(root: PathBuf, run: Option<RunFacts>, window: &mut Window, cx: &mut App) {
    match window.root::<Root>().flatten().and_then(|root| root.read(cx).plugin::<PrSheet>()) {
        Some(sheet) => sheet.update(cx, |sheet, cx| sheet.load(root, run, window, cx)),
        None => log::error!("no pull request sheet in this window"),
    }
}

/// The sheet's fields while it is open.
struct Form {
    start: Start,
    from: String,
    into: String,
    title: Entity<InputState>,
    description: Entity<TextareaState>,
    /// The description was written from a Flock run.
    by_flock: bool,
    draft: bool,
    reviewers: Vec<String>,
    /// Opening the PR.
    busy: bool,
    error: Option<SharedString>,
    /// What had focus before the sheet took it.
    restore: Option<FocusHandle>,
    closing: bool,
}

pub struct PrSheet {
    focus: FocusHandle,
    form: Option<Form>,
    /// Bumped on every load, open and close: which answer may still land,
    /// and the animations' ids.
    generation: u64,
    _task: Option<Task<()>>,
}

impl RootPlugin for PrSheet {}

/// The title and description the sheet starts with, and whether Flock
/// wrote them.
pub fn prefill(run: Option<&RunFacts>, commits: &[String]) -> (String, String, bool) {
    match run {
        Some(run) => (describe::title(run), describe::description(run), true),
        None => {
            let (title, body) = describe::from_commits(commits);
            (title, body, false)
        }
    }
}

/// The colour of `login`'s avatar, the same every time.
fn avatar_color(login: &str, t: &Tokens) -> Hsla {
    let hash = login.bytes().fold(0usize, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte as usize));
    t.avatars[hash % t.avatars.len()]
}

impl PrSheet {
    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self { focus: cx.focus_handle(), form: None, generation: 0, _task: None }
    }

    fn load(&mut self, root: PathBuf, run: Option<RunFacts>, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let work = cx.background_executor().spawn(async move { start(root) });
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(start) => this.show(start, run, window, cx),
                    Err(message) => notify(window, cx, NoticeLevel::Info, message),
                }
            });
        }));
    }

    fn show(&mut self, start: Start, run: Option<RunFacts>, window: &mut Window, cx: &mut Context<Self>) {
        let (title_text, body, by_flock) = prefill(run.as_ref(), &start.commits);
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("What this pull request does"));
        title.update(cx, |input, cx| input.set_value(title_text, window, cx));
        let description = cx.new(|cx| TextareaState::new(window, cx).auto_grow(9, 16).placeholder("Describe the change"));
        description.update(cx, |input, cx| input.set_value(body, window, cx));
        let restore = window.focused(cx).filter(|focused| *focused != self.focus);
        self.form = Some(Form {
            from: start.from.clone(),
            into: start.into.clone(),
            start,
            title: title.clone(),
            description,
            by_flock,
            draft: false,
            reviewers: Vec::new(),
            busy: false,
            error: None,
            restore,
            closing: false,
        });
        self.generation += 1;
        let focus = title.read(cx).focus_handle(cx);
        focus.focus(window, cx);
        cx.notify();
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_mut().filter(|form| !form.closing && !form.busy) else { return };
        form.closing = true;
        let restore = form.restore.take();
        if let Some(restore) = restore {
            restore.focus(window, cx);
        }
        self.generation += 1;
        let fade = motion::duration(FADE_OUT, cx);
        if fade.is_zero() {
            self.form = None;
        } else {
            let generation = self.generation;
            self._task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(fade).await;
                let _ = this.update(cx, |this, cx| {
                    if this.generation == generation {
                        this.form = None;
                        cx.notify();
                    }
                });
            }));
        }
        cx.notify();
    }

    /// Open PR ↵: push the branch, open the PR, close.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_mut().filter(|form| !form.closing && !form.busy) else { return };
        let title = form.title.read(cx).value().trim().to_string();
        if title.is_empty() {
            form.error = Some("Give the pull request a title.".into());
            cx.notify();
            return;
        }
        if form.from == form.into {
            form.error = Some(format!("{} can't be opened into itself: pick another branch.", form.from).into());
            cx.notify();
            return;
        }
        let body = form.description.read(cx).value().to_string();
        let (root, remote, from, into, draft, reviewers) =
            (form.start.root.clone(), form.start.remote.clone(), form.from.clone(), form.into.clone(), form.draft, form.reviewers.clone());
        form.busy = true;
        form.error = None;
        cx.notify();
        let generation = self.generation;
        let work = cx.background_executor().spawn(async move {
            git::push(&root, &remote, &from)?;
            gh::create_pr(&root, &from, &into, &title, &body, draft, &reviewers)
        });
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                let Some(form) = this.form.as_mut() else { return };
                form.busy = false;
                match result {
                    Ok(url) => {
                        notify(window, cx, NoticeLevel::Success, format!("Opened {url}"));
                        this.dismiss(window, cx);
                    }
                    Err(err) => {
                        form.error = Some(format!("{err:#}").into());
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn set_branch(&mut self, into: bool, branch: String, cx: &mut Context<Self>) {
        if let Some(form) = self.form.as_mut() {
            if into {
                form.into = branch
            } else {
                form.from = branch
            }
            form.error = None;
            cx.notify();
        }
    }

    fn toggle_reviewer(&mut self, login: String, cx: &mut Context<Self>) {
        if let Some(form) = self.form.as_mut() {
            match form.reviewers.iter().position(|reviewer| *reviewer == login) {
                Some(ix) => {
                    form.reviewers.remove(ix);
                }
                None => form.reviewers.push(login),
            }
            cx.notify();
        }
    }

    /// A branch select: its icon, the branch in mono, a chevron; the menu
    /// lists the local branches.
    fn branch_select(&self, into: bool, form: &Form, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let current = if into { form.into.clone() } else { form.from.clone() };
        let branches = form.start.branches.clone();
        let weak = cx.weak_entity();
        let picked = current.clone();
        Button::new(if into { "pr-sheet-into" } else { "pr-sheet-from" })
            .ghost()
            .tab_stop(false)
            .w_full()
            .h(px(FIELD_H))
            .px(px(12.))
            .rounded(px(8.))
            .bg(t.text.opacity(0.03))
            .border_1()
            .border_color(t.border_strong)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(9.))
                    .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_muted).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_left()
                            .font_family(t.mono_font.clone())
                            .text_size(px(13.))
                            .text_color(t.text)
                            .child(SharedString::from(current)),
                    )
                    .child(Icon::new(IconName::ChevronDown).size(px(13.)).text_color(t.text_muted).flex_none()),
            )
            .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                menu = menu.min_w(px(260.)).max_h(px(360.)).scrollable(true);
                for branch in &branches {
                    let (weak, branch) = (weak.clone(), branch.clone());
                    menu = menu.item(PopupMenuItem::new(branch.clone()).checked(branch == picked).on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| this.set_branch(into, branch.clone(), cx));
                    }));
                }
                menu
            })
            .into_any_element()
    }

    fn label(text: &'static str, t: &Tokens) -> Div {
        div().text_size(px(13.)).text_color(t.text_secondary).child(text)
    }

    fn render_form(&self, form: &Form, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let title_focused = form.title.read(cx).focus_handle(cx).is_focused(window);
        let description_focused = form.description.read(cx).focus_handle(cx).is_focused(window);
        let field = |focused: bool| {
            div().w_full().rounded(px(8.)).bg(t.text.opacity(0.03)).border_1().border_color(if focused {
                t.accent
            } else {
                t.border_strong
            })
        };
        let draft = form.draft;
        let knob_travel = TOGGLE_W - KNOB - 4.;
        let toggle = div()
            .id("pr-sheet-draft")
            .relative()
            .flex_none()
            .w(px(TOGGLE_W))
            .h(px(TOGGLE_H))
            .rounded(px(TOGGLE_H / 2.))
            .bg(if draft { t.accent } else { t.text_muted.opacity(0.45) })
            .child(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(px(2. + if draft { knob_travel } else { 0. }))
                    .size(px(KNOB))
                    .rounded_full()
                    .bg(if t.dark { t.text } else { t.on_primary }),
            );
        let draft_row = h_flex()
            .id("pr-sheet-draft-row")
            .flex_none()
            .gap(px(10.))
            .cursor_pointer()
            .child(toggle)
            .child(div().text_size(px(13.5)).text_color(t.text).child("Open as draft"))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(form) = this.form.as_mut() {
                    form.draft = !form.draft;
                    cx.notify();
                }
            }));

        let chosen: Vec<AnyElement> = form
            .reviewers
            .iter()
            .enumerate()
            .map(|(ix, login)| {
                let remove = login.clone();
                div()
                    .id(("pr-sheet-reviewer", ix))
                    .flex_none()
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(avatar_color(login, t))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.on_primary)
                    .cursor_pointer()
                    .child(SharedString::from(login.chars().next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default()))
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(format!("Remove {remove}")).build(window, cx))
                    .on_click({
                        let login = login.clone();
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_reviewer(login.clone(), cx))
                    })
                    .into_any_element()
            })
            .collect();
        let suggestions = form.start.collaborators.clone();
        let chosen_logins = form.reviewers.clone();
        let weak = cx.weak_entity();
        let add = Button::new("pr-sheet-add-reviewer")
            .ghost()
            .tab_stop(false)
            .size(px(22.))
            .rounded_full()
            .child(Icon::new(IconName::Plus).size(px(14.)).text_color(t.text_muted))
            .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                menu = menu.min_w(px(220.)).max_h(px(320.)).scrollable(true).label("Ask to review");
                if suggestions.is_empty() {
                    return menu.label("GitHub suggests no one here");
                }
                for login in &suggestions {
                    let (weak, login) = (weak.clone(), login.clone());
                    menu =
                        menu.item(PopupMenuItem::new(login.clone()).checked(chosen_logins.contains(&login)).on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| this.toggle_reviewer(login.clone(), cx));
                        }));
                }
                menu
            });
        let reviewers = h_flex()
            .gap(px(8.))
            .child(div().mr(px(6.)).text_size(px(13.)).text_color(t.text_secondary).child("Reviewers"))
            .children(chosen)
            .child(add);

        let header = h_flex()
            .w_full()
            .h(px(62.))
            .px(px(PAD))
            .border_b_1()
            .border_color(t.border)
            .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Open pull request"));

        let branches = h_flex()
            .w_full()
            .gap(px(30.))
            .child(v_flex().flex_1().min_w_0().gap(px(8.)).child(Self::label("From", t)).child(self.branch_select(false, form, t, cx)))
            .child(v_flex().flex_1().min_w_0().gap(px(8.)).child(Self::label("Into", t)).child(self.branch_select(true, form, t, cx)));

        let title = v_flex().gap(px(8.)).child(Self::label("Title", t)).child(
            field(title_focused)
                .h(px(36.))
                .flex()
                .items_center()
                .px(px(8.))
                .child(Input::new(&form.title).appearance(false).text_size(px(14.))),
        );

        let description = v_flex()
            .gap(px(8.))
            .child(h_flex().gap(px(14.)).child(Self::label("Description", t)).when(form.by_flock, |this| {
                this.child(
                    h_flex()
                        .gap(px(6.))
                        .child(Icon::new(IconName::Sparkles).size(px(12.)).text_color(t.purple))
                        .child(div().text_size(px(12.5)).text_color(t.text_muted).child("Written from the task's run")),
                )
            }))
            .child(
                field(description_focused)
                    .px(px(8.))
                    .py(px(6.))
                    .font_family(t.mono_font.clone())
                    .child(Textarea::new(&form.description).appearance(false).text_size(px(13.))),
            );

        let body = v_flex()
            .w_full()
            .gap(px(16.))
            .px(px(PAD))
            .pt(px(18.))
            .pb(px(22.))
            .child(branches)
            .child(title)
            .child(description)
            .child(h_flex().gap(px(60.)).pt(px(2.)).child(draft_row).child(reviewers));

        let note: AnyElement = match &form.error {
            Some(error) => h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .text_color(t.danger)
                .child(Icon::new(IconName::CircleAlert).size(px(14.)).flex_none())
                .child(div().min_w_0().text_size(px(13.)).child(error.clone()))
                .into_any_element(),
            None => h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .text_color(t.text_muted)
                .child(Icon::new(IconName::Github).size(px(14.)).flex_none())
                .child(div().min_w_0().truncate().text_size(px(13.)).child(SharedString::from(if form.busy {
                    format!("Pushing {} and opening the pull request\u{2026}", form.from)
                } else {
                    format!("Pushes {}, then opens it on GitHub", form.from)
                })))
                .into_any_element(),
        };
        let busy = form.busy;
        let (hover, primary_hover) = (t.hover_bg, t.primary.opacity(0.88));
        let cancel = h_flex()
            .id("pr-sheet-cancel")
            .flex_none()
            .h(px(33.))
            .px(px(16.))
            .rounded(px(8.))
            .border_1()
            .border_color(t.border_strong)
            .text_size(px(13.5))
            .text_color(t.text)
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child("Cancel")
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.dismiss(window, cx)));
        let open = h_flex()
            .id("pr-sheet-open")
            .flex_none()
            .h(px(33.))
            .px(px(20.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(t.primary)
            .text_size(px(13.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.on_primary)
            .child(if busy { "Opening\u{2026}" } else { "Open PR" })
            .child(Icon::new(IconName::CornerDownLeft).size(px(13.)))
            .when(busy, |this| this.opacity(0.7))
            .when(!busy, |this| {
                this.cursor_pointer()
                    .hover(move |this| this.bg(primary_hover))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx)))
            });
        let footer =
            h_flex().w_full().h(px(64.)).px(px(PAD)).gap(px(12.)).border_t_1().border_color(t.border).child(note).child(cancel).child(open);

        v_flex().w_full().child(header).child(body).child(footer).into_any_element()
    }
}

impl Render for PrSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(form) = self.form.as_ref() else {
            return div().into_any_element();
        };
        let t = tokens(cx);
        let open = !form.closing;
        let viewport = window.viewport_size();
        let width = px(WIDTH).min(viewport.width - px(EDGE * 2.)).max(px(0.));
        let content = self.render_form(form, &t, window, cx);
        let sheet = div()
            .id("pr-sheet")
            .relative()
            .w(width)
            .max_h(viewport.height - px(EDGE * 2.))
            .rounded(t.radius_sheet)
            .bg(t.sheet_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.sheet_shadows())
            .overflow_hidden()
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .line_height(relative(1.5))
            .cursor_default()
            .when(open, |sheet| sheet.occlude())
            .child(content);
        let fade_in = motion::duration(FADE_IN, cx);
        let fade_out = motion::duration(FADE_OUT, cx);
        let generation = self.generation;
        let sheet = match (open, fade_in.is_zero()) {
            (true, false) => sheet
                .with_animation(("pr-sheet-in", generation), Animation::new(fade_in).with_easing(ease_out_quint()), |sheet, delta| {
                    sheet.top(px(RISE * (1. - delta)))
                })
                .into_any_element(),
            _ => sheet.into_any_element(),
        };
        let description = form.description.read(cx).focus_handle(cx);
        let overlay = div()
            .id("pr-sheet-overlay")
            .absolute()
            .inset_0()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            // A field's Escape that it didn't need closes the sheet.
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.dismiss(window, cx)))
            // Enter opens the PR, except in the description, where it is a
            // new line (Ctrl+Enter opens it there too).
            .capture_action(cx.listener(move |this, action: &Enter, window, cx| {
                if action.secondary || !description.is_focused(window) {
                    cx.stop_propagation();
                    this.submit(window, cx);
                }
            }))
            .child(div().id("pr-sheet-scrim").absolute().inset_0().bg(t.scrim).when(open, |scrim| {
                scrim
                    .occlude()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| this.dismiss(window, cx)))
            }))
            .child(div().absolute().inset_0().flex().items_center().justify_center().child(sheet));
        match (open, fade_in.is_zero(), fade_out.is_zero()) {
            (true, false, _) => overlay
                .with_animation(("pr-sheet-fade", generation), Animation::new(fade_in).with_easing(ease_out_quint()), |overlay, delta| {
                    overlay.opacity(delta)
                })
                .into_any_element(),
            (false, _, false) => overlay
                .with_animation(("pr-sheet-fade", generation), Animation::new(fade_out).with_easing(ease_out_quint()), |overlay, delta| {
                    overlay.opacity(1. - delta)
                })
                .into_any_element(),
            _ => overlay.into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn after_a_run_flock_writes_the_description() {
        let run = RunFacts { title: Some("Discount codes".into()), prompt: "Add discount codes".into(), ..RunFacts::default() };
        let (title, body, by_flock) = prefill(Some(&run), &["unused".into()]);
        assert_eq!(title, "Discount codes");
        assert!(body.ends_with("Made with dove \u{b7} 1 agent"), "{body}");
        assert!(by_flock);
        let (title, body, by_flock) = prefill(None, &["Cap codes".into()]);
        assert_eq!((title.as_str(), body.as_str(), by_flock), ("Cap codes", "", false));
    }

    #[test]
    fn reviewers_are_the_collaborators_but_me() {
        assert_eq!(gh::parse_logins("whosstyler\njonas\nMira\nmira\n\n", "WhosStyler"), ["jonas", "Mira"]);
    }
}
