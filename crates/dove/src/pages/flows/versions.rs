//! A flow's Versions tab (frame "Agents · Flow · versions and what
//! changed"): every version, newest first (the file now, the saves on this
//! computer since the last commit, the commits that changed it), two picked
//! to compare (A, B); the graph with what B → A added, changed and removed
//! marked; "What changed", change by change, and what a run costs in each;
//! Restore B (Now stays in the list), Copy B as a new flow, See as text.

use std::path::PathBuf;

use chrono::{DateTime, Datelike as _, Local, TimeZone as _};
use dove_flow::{
    Flow,
    diff::{self, Mark},
    project, saves,
    store::FlowStore,
    versions::{self, Me, Source, Version},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Look, button, data::FlowRef, data::Models, git};
use crate::{
    flow_editor::models::{money, run_cost},
    project::NoticeLevel,
    theme::{Tokens, tokens, with_alpha},
    workspace::notify,
};

/// How many commits are read.
const COMMITS: usize = 60;

/// The graph's box: the middle of a 1440×900 window, as the frame draws it.
const GRAPH_W: f32 = 864.;
const GRAPH_H: f32 = 776.;

/// "Today 11:05", "Yesterday 18:20", "Mar 2", "Mar 2, 2025".
pub fn when(at: i64, now: DateTime<Local>) -> String {
    let Some(then) = Local.timestamp_opt(at, 0).single() else { return String::new() };
    let days = now.date_naive().signed_duration_since(then.date_naive()).num_days();
    match days {
        0 => format!("Today {}", then.format("%H:%M")),
        1 => format!("Yesterday {}", then.format("%H:%M")),
        _ if then.year() == now.year() => then.format("%b %-d").to_string(),
        _ => then.format("%b %-d, %Y").to_string(),
    }
}

/// A version's name in lists and buttons: "Now", "Yesterday 18:20".
fn label(version: &Version, now: DateTime<Local>) -> String {
    match version.at {
        None => "Now".into(),
        Some(at) => when(at, now),
    }
}

/// What was read.
struct Read {
    versions: Vec<Version>,
    /// The file (project flows), for the footer.
    file: Option<String>,
    git: bool,
}

/// Reads a flow's versions (blocking).
fn read(at: &FlowRef, models: &Models) -> Read {
    let name = |selector: &str| models.name(selector);
    match at {
        FlowRef::Project(path) => {
            let now = project::read(path).ok();
            let saves = saves::list(&saves::project_dir(path));
            let (commits, me, file, git) = match git::toplevel(path) {
                Some(root) => {
                    let rel = git::relative(&root, path);
                    (git::log(&root, &rel, COMMITS), git::me(&root), rel, true)
                }
                None => {
                    (Vec::new(), Me::default(), path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(), false)
                }
            };
            Read { versions: versions::compose(now.as_ref(), &commits, &saves, &me, &name), file: Some(file), git }
        }
        FlowRef::User(id) => {
            let Some(dir) = dove_agents::native::agent_dir() else { return Read { versions: Vec::new(), file: None, git: false } };
            let store = FlowStore::open(&dir);
            let now = store.load(id).ok();
            let saves = saves::list(&store.saves_dir(id));
            Read { versions: versions::compose(now.as_ref(), &[], &saves, &Me::default(), &name), file: None, git: false }
        }
        FlowRef::Builtin => Read { versions: Vec::new(), file: None, git: false },
    }
}

pub struct VersionsView {
    at: FlowRef,
    models: Models,
    versions: Vec<Version>,
    file: Option<String>,
    git: bool,
    loaded: bool,
    /// The two compared, by index: A (newer side) and B.
    a: usize,
    b: Option<usize>,
    _reading: Option<Task<()>>,
    _library: Option<Subscription>,
}

impl VersionsView {
    pub fn new(at: FlowRef, _: &mut Window, cx: &mut Context<Self>) -> Self {
        // A save, a pull or a restore elsewhere changes the library: read again.
        let library = crate::flow_triggers::FlowLibrary::global(cx).map(|library| cx.observe(&library, |this, _, cx| this.refresh(cx)));
        let mut view = Self {
            at,
            models: super::data::Models::read(cx),
            versions: Vec::new(),
            file: None,
            git: false,
            loaded: false,
            a: 0,
            b: None,
            _reading: None,
            _library: library,
        };
        view.refresh(cx);
        view
    }

    /// Read the versions again (after a save, a pull).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.models = super::data::Models::read(cx);
        let (at, models) = (self.at.clone(), self.models.clone());
        let work = cx.background_executor().spawn(async move { read(&at, &models) });
        self._reading = Some(cx.spawn(async move |this, cx| {
            let read = work.await;
            let _ = this.update(cx, |this, cx| {
                this.versions = read.versions;
                this.file = read.file;
                this.git = read.git;
                this.loaded = true;
                this.a = this.a.min(this.versions.len().saturating_sub(1));
                this.b =
                    this.b.filter(|b| *b < this.versions.len() && *b != this.a).or_else(|| versions::compared_with(&this.versions, this.a));
                cx.notify();
            });
        }));
    }

    /// "Comparing 2 versions" for the editor's header; `None` with fewer.
    pub fn comparing(&self) -> Option<&'static str> {
        self.b.is_some().then_some("Comparing 2 versions")
    }

    /// A click on a version: it becomes B (with Ctrl or Shift: A).
    fn pick(&mut self, ix: usize, as_a: bool, cx: &mut Context<Self>) {
        if as_a {
            if self.b == Some(ix) {
                self.b = Some(self.a);
            }
            self.a = ix;
        } else if ix == self.a {
            return;
        } else {
            self.b = Some(ix);
        }
        cx.notify();
    }

    fn compared(&self) -> Option<(&Version, &Version)> {
        Some((self.versions.get(self.a)?, self.versions.get(self.b?)?))
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((a, b)) = self.compared() else { return };
        let now = Local::now();
        let label = label(b, now);
        // "Sam's version": who made it, by first name.
        let by = if b.by == "You" { "your".to_owned() } else { format!("{}'s", b.by.split_whitespace().next().unwrap_or(&b.by)) };
        let body =
            format!("The flow goes back to {by} version. {}'s version stays in the list, so you can come back to it.", self::label(a, now));
        let (mut flow, at) = (b.flow.clone(), self.at.clone());
        let current = self.versions.first().map(|version| version.flow.clone());
        // The flow keeps its own id (its runs are kept by it), whatever the version says.
        if let Some(current) = &current {
            flow.id = current.id.clone();
        }
        let answer = crate::chrome::confirm::Confirm::new(format!("Restore {label}?"))
            .detail(body)
            .cancel("Cancel")
            .choice("Restore")
            .default_choice(1)
            .ask(window, cx);
        cx.spawn_in(window, async move |view, cx| {
            if answer.await != Some(1) {
                return;
            }
            let _ = view.update_in(cx, |view, window, cx| match write_back(&at, &flow, current.as_ref(), &label) {
                Ok(()) => {
                    crate::flow_triggers::FlowLibrary::refresh_global(cx);
                    view.a = 0;
                    view.b = None;
                    view.refresh(cx);
                    notify(window, cx, NoticeLevel::Info, format!("Restored {label}."));
                }
                Err(error) => notify(window, cx, NoticeLevel::Error, format!("It couldn't be restored: {error}")),
            });
        })
        .detach();
    }

    fn copy_b(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, b)) = self.compared() else { return };
        let mut flow = b.flow.clone();
        flow.name = format!("{} ({})", flow.name, label(b, Local::now()));
        let root = match &self.at {
            FlowRef::Project(path) => path.parent().and_then(|flows| flows.parent()).and_then(|dove| dove.parent()).map(PathBuf::from),
            _ => None,
        };
        let made = match root {
            Some(root) => project::create(&root, &flow).map(|_| ()).map_err(|error| error.to_string()),
            None => match dove_agents::native::agent_dir() {
                Some(dir) => FlowStore::open(&dir).create(flow.clone()).map(|_| ()).map_err(|error| error.to_string()),
                None => Err("no configuration folder".into()),
            },
        };
        match made {
            Ok(()) => {
                crate::flow_triggers::FlowLibrary::refresh_global(cx);
                notify(window, cx, NoticeLevel::Info, format!("Copied as “{}”.", flow.name));
            }
            Err(error) => notify(window, cx, NoticeLevel::Error, format!("It couldn't be copied: {error}")),
        }
    }

    /// The two versions' JSON as a diff, in the editor.
    fn see_as_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((a, b)) = self.compared() else { return };
        let now = Local::now();
        let (old, new) = (dove_flow::to_json(&b.flow), dove_flow::to_json(&a.flow));
        let slug = project::slug(&a.flow.name);
        let (old_name, new_name) =
            (format!("{slug} B {}.json", project::slug(&label(b, now))), format!("{slug} A {}.json", project::slug(&label(a, now))));
        let work = cx.background_executor().spawn(async move { see_as_text_file(&old, &new, &old_name, &new_name, &slug) });
        cx.spawn_in(window, async move |_, cx| {
            let result = see_as_text_outcome(work.await);
            let _ = cx.update(|window, cx| match result {
                SeeTextOutcome::Open(path) => {
                    window.dispatch_action(Box::new(crate::actions::ShowCodeView), cx);
                    crate::pages::changes::reveal_file(&path, None, window, cx);
                }
                SeeTextOutcome::Notify(message) => notify(window, cx, NoticeLevel::Error, message),
            });
        })
        .detach();
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let now = Local::now();
        let items = self.versions.iter().enumerate().map(|(ix, version)| {
            let (is_a, is_b) = (ix == self.a, Some(ix) == self.b);
            let mark = div().flex().flex_none().items_center().justify_center().size(px(20.)).rounded(px(10.)).map(|this| {
                if is_a {
                    this.bg(t.accent).child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.on_accent).child("A"))
                } else if is_b {
                    this.bg(t.surface_active)
                        .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("B"))
                } else {
                    this.bg(t.surface_subtle).child(div().size(px(6.)).rounded(px(3.)).bg(t.text_faint))
                }
            });
            let hash = match &version.source {
                Source::Commit { hash } => Some(hash.clone()),
                _ => None,
            };
            div()
                .id(("flow-version", ix))
                .flex()
                .gap(px(10.))
                .py(px(8.))
                .px(px(10.))
                .rounded(px(8.))
                .when(is_a, |this| this.bg(with_alpha(t.blue, 0x24)))
                .when(is_b, |this| this.bg(t.surface_subtle))
                .when(!is_a && !is_b, |this| this.cursor_pointer().hover(|this| this.bg(t.surface_hover)))
                .child(mark)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(label(version, now)),
                                )
                                .child(div().flex_1())
                                .when_some(hash, |this, hash| {
                                    this.child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_muted))
                                        .child(div().font_family("JetBrains Mono").text_size(px(10.5)).text_color(t.text_muted).child(hash))
                                }),
                        )
                        .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_secondary).child(version.title.clone()))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(version.byline())),
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    let modifiers = event.modifiers();
                    this.pick(ix, modifiers.shift || modifiers.control, cx);
                }))
        });
        let note = if self.git {
            "Versions come from git commits plus saves on this computer."
        } else {
            "Versions are the saves on this computer."
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(260.))
            .h_full()
            .bg(t.chrome_bg)
            .border_r_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .h(px(44.))
                    .px(px(14.))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Versions"))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(self.versions.len().to_string()))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child("Pick two to compare")),
            )
            .child(
                div()
                    .id("flow-versions")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap(px(2.))
                    .py(px(8.))
                    .px(px(6.))
                    .overflow_y_scroll()
                    .when(!self.loaded, |this| {
                        this.child(div().px(px(10.)).text_size(px(12.)).text_color(t.text_muted).child("Reading versions…"))
                    })
                    .children(items),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(6.))
                    .pt(px(12.))
                    .px(px(14.))
                    .pb(px(14.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .when_some(self.file.clone(), |this, file| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(Icon::new(IconName::FileText).size(px(13.)).text_color(t.text_secondary))
                                .child(
                                    div()
                                        .truncate()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(10.5))
                                        .text_color(t.text_secondary)
                                        .child(file),
                                ),
                        )
                    })
                    .child(div().text_size(px(11.)).line_height(px(15.)).text_color(t.text_muted).child(note)),
            )
            .into_any_element()
    }

    fn render_graph(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let legend = div()
            .absolute()
            .left(px(14.))
            .bottom(px(20.))
            .flex()
            .items_center()
            .gap(px(12.))
            .py(px(6.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(with_alpha(t.chrome_bg, 0xeb))
            .border_1()
            .border_color(t.border_subtle)
            .children([("added", t.green), ("changed", t.yellow), ("removed", t.red)].into_iter().map(|(word, color)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(div().size(px(12.)).rounded(px(3.)).border(px(1.5)).border_color(color))
                    .child(div().text_size(px(11.)).text_color(t.text_secondary).child(word))
            }))
            .child(div().text_size(px(11.)).text_color(t.text_muted).child("Everything else is the same"));
        let drawing = match self.compared() {
            Some((a, b)) => {
                let changes = diff::diff(&b.flow, &a.flow, &|selector| self.models.name(selector));
                let shown = diff::shown(&b.flow, &a.flow);
                crate::flow_editor::preview::preview(&shown, GRAPH_W, GRAPH_H, &changes, cx)
            }
            None => match self.versions.first() {
                Some(only) => crate::flow_editor::preview::preview(&only.flow, GRAPH_W, GRAPH_H, &diff::FlowDiff::default(), cx),
                None => div().into_any_element(),
            },
        };
        div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .items_center()
            .justify_center()
            .bg(t.panel_bg)
            .child(drawing)
            .child(legend)
            .into_any_element()
    }

    fn render_changes(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let now = Local::now();
        let section = || div().flex().flex_none().border_b_1().border_color(t.border_subtle);
        let mut panel = div().flex().flex_col().flex_none().w(px(320.)).h_full().bg(t.chrome_bg).border_l_1().border_color(t.border_subtle);
        let Some((a, b)) = self.compared() else {
            return panel
                .child(
                    section()
                        .flex_col()
                        .gap(px(8.))
                        .py(px(12.))
                        .px(px(14.))
                        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("What changed")),
                )
                .child(div().p(px(14.)).text_size(px(12.)).text_color(t.text_muted).child(if self.versions.len() < 2 {
                    "There is one version so far: each save and commit adds one."
                } else {
                    "Pick a version to compare with."
                }))
                .into_any_element();
        };
        let chip = |letter: &'static str, text: String, ours: bool, t: &Tokens| {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .h(px(16.))
                .pl(px(4.))
                .pr(px(6.))
                .rounded(px(5.))
                .bg(if ours { with_alpha(t.blue, 0x2e) } else { t.border_default })
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if ours { t.blue } else { t.text_secondary })
                        .child(letter),
                )
                .child(div().text_size(px(11.5)).text_color(t.text).child(text))
        };
        let changes = diff::diff(&b.flow, &a.flow, &|selector| self.models.name(selector)).changes;
        // As the editor's header beside it says: to the cent.
        let (cost_b, cost_a) = (run_cost(&b.flow), run_cost(&a.flow));
        let b_label = label(b, now);
        panel = panel
            .child(
                section()
                    .flex_col()
                    .gap(px(8.))
                    .py(px(12.))
                    .px(px(14.))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("What changed"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(chip("A", label(a, now), true, &t))
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("compared with"))
                            .child(chip("B", b_label.clone(), false, &t)),
                    ),
            )
            .child(
                div()
                    .id("flow-changes")
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .py(px(4.))
                    .px(px(14.))
                    .overflow_y_scroll()
                    .when(changes.is_empty(), |this| {
                        this.child(div().py(px(8.)).text_size(px(12.)).text_color(t.text_muted).child("They are the same flow."))
                    })
                    .children(changes.into_iter().map(|change| {
                        let (sign, color) = match change.mark {
                            Mark::Added => ("+", t.green),
                            Mark::Removed => ("−", t.red),
                            Mark::Changed => ("~", t.yellow),
                        };
                        div()
                            .flex()
                            .gap(px(9.))
                            .py(px(8.))
                            .border_b_1()
                            .border_color(t.border_subtle)
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .size(px(18.))
                                    .rounded(px(5.))
                                    .bg(with_alpha(color, 0x29))
                                    .font_family("JetBrains Mono")
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color)
                                    .child(sign),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(div().text_size(px(12.5)).line_height(px(17.)).text_color(t.text).child(change.title))
                                    .when(!change.detail.is_empty(), |this| {
                                        this.child(
                                            div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(change.detail),
                                        )
                                    }),
                            )
                    })),
            )
            .child(
                section()
                    .items_center()
                    .gap(px(8.))
                    .py(px(12.))
                    .px(px(14.))
                    .child(Icon::new(IconName::Wallet).size(px(15.)).text_color(t.text_muted))
                    .child(div().text_size(px(12.)).text_color(t.text).child("About a run"))
                    .child(div().flex_1())
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(money(cost_b)))
                    .child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(t.text_muted))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(money(cost_a))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(8.))
                    .pt(px(12.))
                    .px(px(14.))
                    .pb(px(14.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .child(
                        div().flex().child(
                            button("version-restore", format!("Restore {b_label}"), Look::Light, &t)
                                .on_click(cx.listener(|this, _, window, cx| this.restore(window, cx))),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button("version-copy", "Copy B as a new flow", Look::Outline, &t)
                                    .on_click(cx.listener(|this, _, window, cx| this.copy_b(window, cx))),
                            )
                            .child(div().flex_1())
                            .child(
                                button("version-text", "See as text", Look::Outline, &t)
                                    .on_click(cx.listener(|this, _, window, cx| this.see_as_text(window, cx))),
                            ),
                    ),
            );
        panel.into_any_element()
    }
}

#[derive(Debug)]
enum SeeTextOutcome {
    Open(PathBuf),
    Notify(String),
}

fn see_as_text_outcome(result: anyhow::Result<PathBuf>) -> SeeTextOutcome {
    match result {
        Ok(path) => SeeTextOutcome::Open(path),
        Err(error) => SeeTextOutcome::Notify(format!("It couldn't show the flow as text: {error:#}")),
    }
}

/// Build the text diff off the UI thread. Errors cannot create an editor file.
fn see_as_text_file(old: &str, new: &str, old_name: &str, new_name: &str, slug: &str) -> anyhow::Result<PathBuf> {
    see_as_text_file_with(slug, || git::diff_texts(old, new, old_name, new_name))
}

fn see_as_text_file_with(slug: &str, diff: impl FnOnce() -> anyhow::Result<String>) -> anyhow::Result<PathBuf> {
    use anyhow::Context as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let text = diff()?;
    let path = std::env::temp_dir().join(format!("{slug}-{}-{}.diff", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&path, text)
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&path);
        })
        .with_context(|| format!("writing text diff {}", path.display()))?;
    Ok(path)
}

/// Writes `flow` back as the flow at `at`, keeping what it was as a save
/// first so the version restored over stays in the list.
fn write_back(at: &FlowRef, flow: &Flow, current: Option<&Flow>, label: &str) -> std::io::Result<()> {
    match at {
        FlowRef::Project(path) => {
            if let Some(current) = current {
                saves::record(&saves::project_dir(path), current, None, saves::now_ms())?;
            }
            project::save_noted(path, flow, Some(&format!("Restored {label}")))
        }
        FlowRef::User(id) => {
            let dir = dove_agents::native::agent_dir().ok_or_else(|| std::io::Error::other("no configuration folder"))?;
            let mut flow = Flow { id: id.clone(), ..flow.clone() };
            FlowStore::open(&dir).save(&mut flow)
        }
        FlowRef::Builtin => Ok(()),
    }
}

impl Render for VersionsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().flex().size_full().child(self.render_list(cx)).child(self.render_graph(cx)).child(self.render_changes(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn see_as_text_equal_and_different_have_real_diff_contents() {
        let equal = see_as_text_file("same\n", "same\n", "old.json", "new.json", "equal").unwrap();
        assert!(matches!(see_as_text_outcome(Ok(equal.clone())), SeeTextOutcome::Open(path) if path == equal));
        assert_eq!(std::fs::read_to_string(&equal).unwrap(), "");
        std::fs::remove_file(equal).unwrap();
        let different = see_as_text_file("old\n", "new\n", "old.json", "new.json", "different").unwrap();
        assert!(matches!(see_as_text_outcome(Ok(different.clone())), SeeTextOutcome::Open(path) if path == different));
        let patch = std::fs::read_to_string(&different).unwrap();
        assert!(patch.starts_with("diff --git ") && patch.contains("-old") && patch.contains("+new"), "{patch}");
        std::fs::remove_file(different).unwrap();
    }

    #[test]
    fn see_as_text_missing_operand_returns_error_without_editor_file() {
        let slug = format!("missing-operand-{}", std::process::id());
        let result = see_as_text_file("old", "new", "old.json", "missing/new.json", &slug);
        assert!(result.is_err());
        let prefix = format!("{slug}-{}-", std::process::id());
        assert!(
            !std::fs::read_dir(std::env::temp_dir())
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix)),
            "an error must not leave a diff file for the editor"
        );
    }

    #[test]
    fn see_as_text_missing_operand_and_spawn_failure_notify_instead_of_opening() {
        let slug = format!("notice-{}", std::process::id());
        let missing = see_as_text_file("old", "new", "old.json", "missing/new.json", &slug);
        let outcome = see_as_text_outcome(missing);
        assert!(matches!(&outcome, SeeTextOutcome::Notify(message) if message.contains("invalid diff operand name")), "{outcome:?}");
        let root = std::env::temp_dir();
        let dir = root.join(format!(
            "dove-spawn-versions-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("old"), dir.join("new"));
        std::fs::write(&a, "old").unwrap();
        std::fs::write(&b, "new").unwrap();
        let missing_cwd = dir.join("missing-cwd");
        let expected_os_error = std::process::Command::new("git").current_dir(&missing_cwd).output().unwrap_err().to_string();
        let spawned = see_as_text_file_with(&slug, || dove_git::cli::diff_no_index(&missing_cwd, &a, &b));
        let outcome = see_as_text_outcome(spawned);
        assert!(
            matches!(
                &outcome,
                SeeTextOutcome::Notify(message) if message.contains("running git diff --no-index") && message.contains(&expected_os_error)
            ),
            "{outcome:?}"
        );
        let prefix = format!("{slug}-{}-", std::process::id());
        assert!(
            !std::fs::read_dir(&root).unwrap().filter_map(Result::ok).any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix)),
            "a spawn failure must not leave a diff file for the editor"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn see_as_text_git_failure_notifies_with_status_and_stderr_without_editor_file() {
        let slug = format!("git-error-{}", std::process::id());
        let dir = std::env::temp_dir().join(format!(
            "dove-versions-git-error-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dove_git::cli::git_checked(&dir, &["init", "-q"]).unwrap();
        let (a, b) = (dir.join("old.json"), dir.join("new.json"));
        std::fs::write(&a, "old\n").unwrap();
        std::fs::write(&b, "new\n").unwrap();
        std::fs::write(dir.join(".git/config"), "[core\n").unwrap();
        let outcome = see_as_text_outcome(see_as_text_file_with(&slug, || dove_git::cli::diff_no_index(&dir, &a, &b)));
        assert!(
            matches!(&outcome, SeeTextOutcome::Notify(message) if message.contains("exit 128") && message.contains("bad config line")),
            "{outcome:?}"
        );
        let prefix = format!("{slug}-{}-", std::process::id());
        assert!(
            !std::fs::read_dir(std::env::temp_dir())
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix)),
            "a Git failure must not leave a diff file for the editor"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn times_read_as_the_design() {
        let now = Local.with_ymd_and_hms(2026, 12, 7, 16, 0, 0).unwrap();
        let at = |y, m, d, h, min| Local.with_ymd_and_hms(y, m, d, h, min, 0).unwrap().timestamp();
        assert_eq!(when(at(2026, 12, 7, 11, 5), now), "Today 11:05");
        assert_eq!(when(at(2026, 12, 6, 18, 20), now), "Yesterday 18:20");
        assert_eq!(when(at(2026, 3, 2, 9, 0), now), "Mar 2");
        assert_eq!(when(at(2025, 3, 1, 9, 0), now), "Mar 1, 2025");
    }
}
