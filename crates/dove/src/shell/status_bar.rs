//! The status bar (layer "Status bar"): the branch and what isn't pushed,
//! the problems, the agents working and waiting on you, then the active
//! file's line and column, indentation, encoding and language. Every item
//! opens a popup upward from it (frame "Status bar · popups"); the item
//! stays pressed while its popup is open.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, tooltip::{ManagedTooltipExt as _, Tooltip}};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{ShowAgents, ShowProblems},
    kit,
    shell::popups::{Anchors, Popup, ShellPopups, Slot, probe},
    theme::{Tokens, tokens},
};

pub const HEIGHT: Pixels = px(28.);

/// What the bar shows; the workspace fills it in each frame.
pub struct StatusInfo {
    /// The branch, and how many commits are ahead of and behind its upstream.
    pub branch: Option<(SharedString, usize, usize)>,
    /// Errors and warnings.
    pub problems: (usize, usize),
    /// Agents working, and tasks waiting on you.
    pub working: usize,
    pub needs_you: usize,
    /// The active file's caret ("Ln 44, Col 17"), indentation ("Spaces: 4"),
    /// encoding and language.
    pub cursor: Option<SharedString>,
    pub indent: Option<SharedString>,
    pub encoding: Option<SharedString>,
    pub language: Option<SharedString>,
    /// A live debug session ("Debugging dove · paused") and whether it is
    /// paused (yellow), shown in the caret's place where there is none.
    pub debug: Option<(SharedString, bool)>,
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
            problems: (0, 0),
            working: 0,
            needs_you: 0,
            cursor: None,
            indent: None,
            encoding: None,
            language: None,
            debug: None,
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
    item(id, popup, info, slot, t).text_color(t.text_muted).child(text)
}

impl RenderOnce for StatusBar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let StatusInfo {
            branch,
            problems,
            working,
            needs_you,
            cursor,
            indent,
            encoding,
            language,
            debug,
            extras,
            popups,
            anchors,
            open,
        } = self.info;
        let debug = debug.filter(|_| cursor.is_none());
        let info = (&popups, open);
        let (errors, warnings) = problems;
        let problems = item("status-problems", Popup::Problems, info, &anchors.problems, &t)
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
            });
        let agents = (working > 0 || needs_you > 0).then(|| {
            let hover = t.veil(0x14);
            item("status-agents", Popup::Agents, info, &anchors.agents, &t)
                .when(open != Some(Popup::Agents), |this| {
                    this.managed_tooltip(|window, cx| Tooltip::new("Agents").action(&ShowAgents, None).build(window, cx))
                })
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .py(px(2.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .bg(t.veil(0x0d))
                        .hover(move |this| this.bg(hover))
                        .when(working > 0, |this| {
                            this.child(kit::dot(t.green)).child(div().text_color(t.text_secondary).child(if working == 1 {
                                "1 agent working".to_string()
                            } else {
                                format!("{working} agents working")
                            }))
                        })
                        .when(needs_you > 0, |this| {
                            this.child(kit::dot(t.yellow)).child(div().text_color(t.yellow).child(if needs_you == 1 {
                                "1 needs you".to_string()
                            } else {
                                format!("{needs_you} need you")
                            }))
                        }),
                )
        });
        div()
            .id("status-bar")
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
                if ahead > 0 {
                    label.push_str(&format!(" ↑{ahead}"));
                }
                if behind > 0 {
                    label.push_str(&format!(" ↓{behind}"));
                }
                this.child(
                    item("status-branch", Popup::StatusBranch, info, &anchors.status_branch, &t)
                        .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_secondary))
                        .child(div().text_color(t.text_secondary).child(label)),
                )
            })
            .child(problems)
            .children(agents)
            .children(extras)
            .child(div().flex_1())
            .when_some(cursor, |this, cursor| {
                this.child(plain("status-cursor", Popup::GoToLine, cursor, info, &anchors.cursor, &t))
            })
            .when_some(debug, |this, (text, paused)| {
                this.child(div().flex_none().text_color(if paused { t.yellow } else { t.text_muted }).child(text))
            })
            .when_some(indent, |this, indent| {
                this.child(plain("status-indent", Popup::Indent, indent, info, &anchors.indent, &t))
            })
            .when_some(encoding, |this, encoding| {
                this.child(div().flex_none().text_color(t.text_muted).child(encoding))
            })
            .when_some(language, |this, language| {
                this.child(plain("status-language", Popup::Language, language, info, &anchors.language, &t))
            })
    }
}
