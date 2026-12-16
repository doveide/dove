//! The status bar (layer "Status bar"): the branch and what isn't pushed,
//! the problems, the agents working and waiting on you, then the active
//! file's line and column, indentation, encoding and language. Every item
//! opens a popup upward from it (frame "Status bar · popups"); the item
//! stays pressed while its popup is open.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{ShowAgents, ShowProblems},
    kit::{self, Control as _},
    shell::popups::{Anchors, Popup, ShellPopups, Slot, probe},
    theme::{Tokens, tokens},
};

pub const HEIGHT: Pixels = px(28.);

/// What the bar shows; the workspace fills it in each frame.
pub struct StatusInfo {
    /// The branch, and how many commits are ahead of and behind its upstream.
    pub branch: Option<(SharedString, usize, usize)>,
    /// Errors and warnings; `None` with no project open (no item at all).
    pub problems: Option<(usize, usize)>,
    /// Agents working, agents you paused, tasks waiting for a free slot
    /// (Settings › Agents › Tasks at once), and tasks waiting on you; then
    /// tasks of the other projects waiting on you, and agents at work on
    /// them.
    pub working: usize,
    pub paused: usize,
    pub waiting: usize,
    pub needs_you: usize,
    pub needs_elsewhere: usize,
    pub working_elsewhere: usize,
    /// The active file's caret ("Ln 44, Col 17"), indentation ("Spaces: 4"),
    /// encoding and language.
    pub cursor: Option<SharedString>,
    pub indent: Option<SharedString>,
    pub encoding: Option<SharedString>,
    pub language: Option<SharedString>,
    /// A live debug session ("Debugging dove · paused") and whether it is
    /// paused (yellow), shown in the caret's place where there is none.
    pub debug: Option<(SharedString, bool)>,
    /// In the Binary view, in the caret's place: the active binary's
    /// architecture, format, selected address and function ("x64", "PE",
    /// "0x140001300", "main"), or what happens while it opens.
    pub binary: Vec<SharedString>,
    /// Items of features outside the design, after the agents: a Live
    /// Share session's people, a remote project's host.
    pub extras: Vec<AnyElement>,
    /// The popups the items open, where the items sit, and the one open.
    pub popups: WeakEntity<ShellPopups>,
    pub anchors: Rc<Anchors>,
    pub open: Option<Popup>,
}

impl StatusInfo {
    /// The bar with nothing in it but its popups (no project open).
    pub fn empty(popups: WeakEntity<ShellPopups>, anchors: Rc<Anchors>, open: Option<Popup>) -> Self {
        Self {
            branch: None,
            problems: None,
            working: 0,
            paused: 0,
            waiting: 0,
            needs_you: 0,
            needs_elsewhere: 0,
            working_elsewhere: 0,
            cursor: None,
            indent: None,
            encoding: None,
            language: None,
            debug: None,
            binary: Vec::new(),
            extras: Vec::new(),
            popups,
            anchors,
            open,
        }
    }
}

#[derive(IntoElement)]
pub struct StatusBar {
    info: StatusInfo,
}

impl StatusBar {
    pub fn new(info: StatusInfo) -> Self {
        Self { info }
    }
}

/// What a screen reader calls the item that opens `popup`.
fn popup_name(popup: Popup) -> &'static str {
    match popup {
        Popup::Problems => "Problems",
        Popup::Agents => "Agents",
        Popup::StatusBranch => "Branch",
        Popup::GoToLine => "Go to line",
        Popup::Indent => "Indentation",
        Popup::Language => "Language",
        Popup::Suggestions => "Suggestions as you type",
        Popup::Spend => "Spent today",
        Popup::Servers => "Servers running",
        _ => "Status",
    }
}

/// What the agents item says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentsPart {
    Working,
    /// Paused by you: on a task, not at work until you resume them.
    Paused,
    Waiting,
    NeedsYou,
}

/// The agents item's parts, in order: "1 agent working" ("1 working" in a
/// compact bar), "1 paused", "2 waiting", "1 needs you"; none counted, no
/// part.
fn agents_parts(working: usize, paused: usize, waiting: usize, needs_you: usize, compact: bool) -> Vec<(AgentsPart, String)> {
    let working = match working {
        0 => None,
        count if compact => Some(format!("{count} working")),
        1 => Some("1 agent working".to_string()),
        count => Some(format!("{count} agents working")),
    };
    let needs_you = match needs_you {
        0 => None,
        1 => Some("1 needs you".to_string()),
        count => Some(format!("{count} need you")),
    };
    [
        (AgentsPart::Working, working),
        (AgentsPart::Paused, (paused > 0).then(|| format!("{paused} paused"))),
        (AgentsPart::Waiting, (waiting > 0).then(|| format!("{waiting} waiting"))),
        (AgentsPart::NeedsYou, needs_you),
    ]
    .into_iter()
    .filter_map(|(part, text)| Some((part, text?)))
    .collect()
}

/// What the other projects' item says, in order: "1 needs you in another
/// project" ("1 elsewhere" in a compact bar), "3 working in other
/// projects" ("3 working elsewhere"); none counted, no part.
fn elsewhere_parts(needs: usize, working: usize, compact: bool) -> Vec<(AgentsPart, String)> {
    let needs = match (needs, compact) {
        (0, _) => None,
        (count, true) => Some(format!("{count} elsewhere")),
        (1, false) => Some("1 needs you in another project".to_owned()),
        (count, false) => Some(format!("{count} need you in other projects")),
    };
    let working = match (working, compact) {
        (0, _) => None,
        (count, true) => Some(format!("{count} working elsewhere")),
        (1, false) => Some("1 working in another project".to_owned()),
        (count, false) => Some(format!("{count} working in other projects")),
    };
    [(AgentsPart::NeedsYou, needs), (AgentsPart::Working, working)].into_iter().filter_map(|(part, text)| Some((part, text?))).collect()
}

/// A clickable item: hover lifts it a little, its popup open presses it.
/// The 6px either side is the pressed fill's, taken back by the margin so
/// the text sits where the design puts it.
fn item(id: &'static str, popup: Popup, info: (&WeakEntity<ShellPopups>, Option<Popup>), slot: &Slot, t: &Tokens) -> Stateful<Div> {
    let hover = t.veil(0x0d);
    let open = info.1 == Some(popup);
    let popups = info.0.clone();
    div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(22.))
        .px(px(6.))
        .mx(px(-6.))
        .rounded(px(5.))
        .cursor_pointer()
        .when(open, |this| this.bg(t.veil(0x1a)))
        .when(!open, |this| this.hover(move |this| this.bg(hover)))
        .control(accesskit::Role::Button, popup_name(popup), t)
        .aria_expanded(open)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            let _ = popups.update(cx, |popups, cx| popups.toggle(popup, window, cx));
        })
        .child(probe(slot.clone()))
}

fn plain(
    id: &'static str,
    popup: Popup,
    text: SharedString,
    info: (&WeakEntity<ShellPopups>, Option<Popup>),
    slot: &Slot,
    t: &Tokens,
) -> Stateful<Div> {
    // Named by what it shows: "Language: Rust", "Go to line: Ln 44, Col 17".
    let name = format!("{}: {text}", popup_name(popup));
    item(id, popup, info, slot, t).aria_label(name).text_color(t.text_muted).child(text)
}

impl RenderOnce for StatusBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        // A narrow window (`crate::narrow`) keeps the branch, the agents,
        // the line and the language; narrower, the branch and what needs
        // you.
        let fit = crate::narrow::Fit::of(window);
        let StatusInfo {
            branch,
            problems,
            working,
            paused,
            waiting,
            needs_you,
            needs_elsewhere,
            working_elsewhere,
            cursor,
            indent,
            encoding,
            language,
            debug,
            binary,
            extras,
            popups,
            anchors,
            open,
        } = self.info;
        // A narrow window keeps where you are (the address) only.
        let binary = binary_words(binary, fit.compact_bar);
        let debug = debug.filter(|_| cursor.is_none());
        let (indent, encoding) = if fit.compact_bar { (None, None) } else { (indent, encoding) };
        let cursor = if fit.icon_tabs {
            None
        } else if fit.compact_bar {
            // "Ln 44, Col 17" → "Ln 44".
            cursor.map(|cursor| cursor.split(',').next().map_or_else(|| cursor.clone(), |line| SharedString::from(line.to_string())))
        } else {
            cursor
        };
        let language = language.filter(|_| !fit.icon_tabs);
        let (working, paused, waiting) = if fit.icon_tabs { (0, 0, 0) } else { (working, paused, waiting) };
        let info = (&popups, open);
        let problems = problems.map(|(errors, warnings)| {
            let name = match (errors, warnings) {
                (0, 0) => "No problems".to_string(),
                (errors, warnings) => format!("Problems: {errors} errors, {warnings} warnings"),
            };
            item("status-problems", Popup::Problems, info, &anchors.problems, &t)
                .aria_label(name)
                .when(open != Some(Popup::Problems), |this| {
                    this.managed_tooltip(|window, cx| Tooltip::new("Problems").action(&ShowProblems, None).build(window, cx))
                })
                .map(|this| {
                    if errors == 0 && warnings == 0 {
                        this.child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green))
                            .child(div().text_color(t.text_secondary).child("No problems"))
                    } else {
                        this.when(errors > 0, |this| {
                            this.child(Icon::new(IconName::CircleX).size(px(12.)).text_color(t.red))
                                .child(div().text_color(t.text_secondary).child(errors.to_string()))
                        })
                        .when(warnings > 0, |this| {
                            this.child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.yellow))
                                .child(div().text_color(t.text_secondary).child(warnings.to_string()))
                        })
                    }
                })
        });
        let parts = agents_parts(working, paused, waiting, needs_you, fit.compact_bar);
        let agents = (!parts.is_empty()).then(|| {
            let label =
                agents_parts(working, paused, waiting, needs_you, true).into_iter().map(|(_, text)| text).collect::<Vec<_>>().join(", ");
            let hover = t.veil(0x14);
            item("status-agents", Popup::Agents, info, &anchors.agents, &t)
                .aria_label(label)
                .when(open != Some(Popup::Agents), |this| {
                    this.managed_tooltip(|window, cx| Tooltip::new("Agents").action(&ShowAgents, None).build(window, cx))
                })
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .when(!fit.compact_bar, |this| {
                            this.py(px(2.)).px(px(8.)).rounded(px(6.)).bg(t.veil(0x0d)).hover(move |this| this.bg(hover))
                        })
                        .when(fit.compact_bar, |this| this.gap(px(5.)))
                        .children(parts.into_iter().flat_map(|(part, text)| {
                            let (mark, color) = match part {
                                AgentsPart::Working => (kit::dot(t.green).into_any_element(), t.text_secondary),
                                AgentsPart::Paused => {
                                    (Icon::new(IconName::Pause).size(px(11.)).text_color(t.text_muted).into_any_element(), t.text_secondary)
                                }
                                AgentsPart::Waiting => (kit::dot(t.text_muted).into_any_element(), t.text_secondary),
                                AgentsPart::NeedsYou => (kit::dot(t.yellow).into_any_element(), t.yellow),
                            };
                            [mark, div().text_color(color).child(text).into_any_element()]
                        })),
                )
        });
        // Tasks of other projects waiting on you (#290) and agents at work
        // there (#350): the bar says so whichever project is in front, and
        // opens the projects list, which says which and goes there.
        let working_elsewhere = if fit.icon_tabs { 0 } else { working_elsewhere };
        let parts = elsewhere_parts(needs_elsewhere, working_elsewhere, fit.compact_bar);
        let elsewhere = (!parts.is_empty()).then(|| {
            let label = parts.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>().join(", ");
            let (popups, hover) = (popups.clone(), t.veil(0x0d));
            div()
                .id("status-elsewhere")
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                .h(px(22.))
                .px(px(6.))
                .mx(px(-6.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .control(accesskit::Role::Button, "Projects", &t)
                .aria_label(label)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    let _ = popups.update(cx, |popups, cx| popups.toggle(Popup::ProjectPicker, window, cx));
                })
                .children(parts.into_iter().flat_map(|(part, text)| {
                    let (dot, color) = match part {
                        AgentsPart::NeedsYou => (t.yellow, t.yellow),
                        _ => (t.green, t.text_muted),
                    };
                    [kit::dot(dot).into_any_element(), div().text_color(color).child(text).into_any_element()]
                }))
        });
        div()
            .id("status-bar")
            .role(accesskit::Role::Status)
            .aria_label("Status bar")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(16.))
            .w_full()
            .h(HEIGHT)
            .px(px(14.))
            .bg(t.chrome_bg)
            .text_size(px(11.5))
            .whitespace_nowrap()
            .when_some(branch, |this, (name, ahead, behind)| {
                let mut label = name.to_string();
                let mut spoken = format!("Branch: {name}");
                if ahead > 0 {
                    label.push_str(&format!(" ↑{ahead}"));
                    spoken.push_str(&format!(", {ahead} to push"));
                }
                if behind > 0 {
                    label.push_str(&format!(" ↓{behind}"));
                    spoken.push_str(&format!(", {behind} to pull"));
                }
                this.child(
                    item("status-branch", Popup::StatusBranch, info, &anchors.status_branch, &t)
                        .aria_label(spoken)
                        .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_secondary))
                        .child(div().text_color(t.text_secondary).child(label)),
                )
            })
            .when(!fit.compact_bar, |this| this.children(problems))
            .children(agents)
            .children(elsewhere)
            // Servers agents left running in this window's projects: each with Stop.
            .when_some(crate::servers::status_text(window, cx).filter(|_| !fit.icon_tabs), |this, text| {
                this.child(
                    item("status-servers", Popup::Servers, info, &anchors.servers, &t)
                        .aria_label(text.clone())
                        .child(Icon::new(IconName::Server).size(px(13.)).text_color(t.text_secondary))
                        .child(div().text_color(t.text_secondary).child(text)),
                )
            })
            .children(extras)
            .child(div().flex_1())
            .when_some(cursor, |this, cursor| this.child(plain("status-cursor", Popup::GoToLine, cursor, info, &anchors.cursor, &t)))
            .when_some(debug, |this, (text, paused)| {
                this.child(div().flex_none().text_color(if paused { t.yellow } else { t.text_muted }).child(text))
            })
            .children(binary.into_iter().map(|word| div().flex_none().text_color(t.text_muted).child(word)))
            // Suggestions as you type, while a file is in front (sheet
            // 162146): lit while they show, else why not.
            .when(indent.is_some(), |this| {
                let (words, on) = crate::shell::suggestions::status(cx);
                this.child(
                    item("status-suggestions", Popup::Suggestions, info, &anchors.suggestions, &t)
                        .aria_label(format!("Suggestions as you type: {words}"))
                        .mx(px(0.))
                        .pl(px(7.))
                        .pr(px(8.))
                        .h(px(18.))
                        .when(on, |this| this.bg(t.veil(0x1f)))
                        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(if on { t.text } else { t.text_muted }))
                        .child(div().text_color(if on { t.text } else { t.text_muted }).child(words)),
                )
            })
            .when_some(indent, |this, indent| this.child(plain("status-indent", Popup::Indent, indent, info, &anchors.indent, &t)))
            // Today's spend (sheet 156515): its popover lists the tasks
            // that cost the most.
            .when_some(crate::spending::popover::status_text(cx), |this, spent| {
                this.child(
                    item("status-spend", Popup::Spend, info, &anchors.spend, &t)
                        .aria_label(format!("Spent today: {spent}"))
                        .mx(px(0.))
                        .pl(px(7.))
                        .pr(px(8.))
                        .h(px(19.))
                        .bg(t.veil(0x1f))
                        .child(Icon::new(IconName::Wallet).size(px(15.)).text_color(t.text_secondary))
                        .child(div().text_color(t.text).child(spent)),
                )
            })
            .when_some(encoding, |this, encoding| this.child(div().flex_none().text_color(t.text_muted).child(encoding)))
            .when_some(language, |this, language| {
                this.child(plain("status-language", Popup::Language, language, info, &anchors.language, &t))
            })
    }
}

/// The Binary view's words the bar has room for: all of them, or in a
/// compact bar the address alone (a word starting `0x`), else the first.
fn binary_words(words: Vec<SharedString>, compact: bool) -> Vec<SharedString> {
    if !compact || words.len() <= 1 {
        return words;
    }
    let address = words.iter().position(|word| word.starts_with("0x")).unwrap_or(0);
    words.into_iter().nth(address).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::{AgentsPart, agents_parts, binary_words, elsewhere_parts};

    #[test]
    fn a_compact_bar_keeps_the_binarys_address() {
        let words = || vec!["x64".into(), "PE".into(), "0x140001300".into(), "main".into()];
        assert_eq!(binary_words(words(), false).len(), 4);
        assert_eq!(binary_words(words(), true), ["0x140001300"]);
        assert_eq!(binary_words(vec!["Opening a.exe…".into()], true), ["Opening a.exe…"]);
    }

    /// #349: a task you paused reads "1 paused", not "1 agent working".
    #[test]
    fn paused_agents_read_as_paused_not_working() {
        let texts = |parts: Vec<(AgentsPart, String)>| parts.into_iter().map(|(_, text)| text).collect::<Vec<_>>();
        assert_eq!(texts(agents_parts(1, 0, 0, 0, false)), ["1 agent working"]);
        assert_eq!(agents_parts(0, 1, 0, 0, false), [(AgentsPart::Paused, "1 paused".to_string())]);
        assert_eq!(texts(agents_parts(2, 3, 1, 1, false)), ["2 agents working", "3 paused", "1 waiting", "1 needs you"]);
        assert_eq!(texts(agents_parts(2, 1, 0, 2, true)), ["2 working", "1 paused", "2 need you"]);
        assert!(agents_parts(0, 0, 0, 0, false).is_empty(), "nothing to count: no item");
    }

    /// #350: a window whose project is idle says what works in the others.
    #[test]
    fn agents_at_work_in_other_projects_are_said() {
        let texts = |parts: Vec<(AgentsPart, String)>| parts.into_iter().map(|(_, text)| text).collect::<Vec<_>>();
        assert_eq!(texts(elsewhere_parts(0, 3, false)), ["3 working in other projects"]);
        assert_eq!(texts(elsewhere_parts(0, 1, false)), ["1 working in another project"]);
        assert_eq!(texts(elsewhere_parts(1, 2, false)), ["1 needs you in another project", "2 working in other projects"]);
        assert_eq!(texts(elsewhere_parts(2, 3, true)), ["2 elsewhere", "3 working elsewhere"]);
        assert!(elsewhere_parts(0, 0, false).is_empty(), "nothing elsewhere: no item");
    }
}
