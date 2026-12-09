//! The step list (`design/agent-tools/computer-use-driving.png`, bottom
//! right): what the agent did, does now and will do next while it drives,
//! from its `plan` (each op's own words where it gave none), with Open in
//! chat.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Who, card};
use crate::theme::tokens;

/// A row's place in the drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Done,
    Now,
    Next,
}

/// The steps of one drive (from the first op until the bar goes).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepLog {
    done: Vec<String>,
    /// The step of the op running (or that just ran), with its call id.
    now: Option<(String, String)>,
    next: Vec<String>,
}

/// Done rows shown at most (the latest), and next rows.
const DONE_ROWS: usize = 3;
const NEXT_ROWS: usize = 3;

impl StepLog {
    /// Op `item_id` began: `step` says what it does, `plan` what the model
    /// said it is doing from here on (this op first; may be empty).
    pub fn begin(&mut self, item_id: &str, step: &str, plan: &[String]) {
        if self.now.as_ref().is_some_and(|(id, _)| id == item_id) {
            return;
        }
        if let Some((_, previous)) = self.now.take() {
            self.done.push(previous);
        }
        let now = if let Some((first, rest)) = plan.split_first() {
            self.next = rest.to_vec();
            first.clone()
        } else if !self.next.is_empty() {
            self.next.remove(0)
        } else {
            step.to_owned()
        };
        self.now = Some((item_id.to_owned(), now));
    }

    /// The rows to show: the latest done, the one now (done too once it
    /// ended: `live` false), the next ones. Each in its tense.
    pub fn rows(&self, live: bool) -> Vec<(Mark, String)> {
        let mut rows: Vec<(Mark, String)> = Vec::new();
        let mut done: Vec<&String> = self.done.iter().collect();
        let now = self.now.as_ref().map(|(_, step)| step);
        if !live && let Some(now) = now {
            done.push(now);
        }
        let skip = done.len().saturating_sub(DONE_ROWS);
        rows.extend(done.into_iter().skip(skip).map(|step| (Mark::Done, past(step))));
        if live && let Some(now) = now {
            rows.push((Mark::Now, doing(now)));
        }
        rows.extend(self.next.iter().take(NEXT_ROWS).map(|step| (Mark::Next, next(step))));
        rows
    }
}

/// Verbs a step may start with: the step's word, its past, its `-ing`.
const VERBS: &[(&str, &str, &str)] = &[
    ("click", "clicked", "clicking"),
    ("double-click", "double-clicked", "double-clicking"),
    ("triple-click", "triple-clicked", "triple-clicking"),
    ("right-click", "right-clicked", "right-clicking"),
    ("middle-click", "middle-clicked", "middle-clicking"),
    ("type", "typed", "typing"),
    ("press", "pressed", "pressing"),
    ("scroll", "scrolled", "scrolling"),
    ("drag", "dragged", "dragging"),
    ("move", "moved", "moving"),
    ("point", "pointed", "pointing"),
    ("focus", "focused", "focusing"),
    ("open", "opened", "opening"),
    ("close", "closed", "closing"),
    ("select", "selected", "selecting"),
    ("save", "saved", "saving"),
    ("enter", "entered", "entering"),
    ("paste", "pasted", "pasting"),
    ("copy", "copied", "copying"),
    ("set", "set", "setting"),
    ("read", "read", "reading"),
    ("choose", "chose", "choosing"),
    ("check", "checked", "checking"),
    ("uncheck", "unchecked", "unchecking"),
    ("fill", "filled", "filling"),
    ("switch", "switched", "switching"),
    ("go", "went", "going"),
    ("find", "found", "finding"),
    ("search", "searched", "searching"),
    ("wait", "waited", "waiting"),
    ("expand", "expanded", "expanding"),
    ("collapse", "collapsed", "collapsing"),
    ("tab", "tabbed", "tabbing"),
    ("submit", "submitted", "submitting"),
    ("tick", "ticked", "ticking"),
    ("untick", "unticked", "unticking"),
    ("toggle", "toggled", "toggling"),
    ("turn", "turned", "turning"),
    ("enable", "enabled", "enabling"),
    ("disable", "disabled", "disabling"),
    ("pick", "picked", "picking"),
    ("add", "added", "adding"),
    ("remove", "removed", "removing"),
    ("delete", "deleted", "deleting"),
    ("rename", "renamed", "renaming"),
    ("hover", "hovered", "hovering"),
];

/// Which form [`retense`] gives.
#[derive(Clone, Copy)]
enum Tense {
    Base,
    Past,
    Doing,
}

/// `step` with its first word in `tense`, keeping its capital; the word
/// may come in any of its forms (a plan that says `Clicking Save`), and
/// unknown verbs stay as they are.
fn retense(step: &str, tense: Tense) -> String {
    let (word, rest) = step.split_once(' ').unwrap_or((step, ""));
    let lower = word.to_lowercase();
    let Some(&(base, past, doing)) = VERBS.iter().find(|forms| [forms.0, forms.1, forms.2].contains(&lower.as_str())) else {
        return step.to_owned();
    };
    let mut changed = match tense {
        Tense::Base => base,
        Tense::Past => past,
        Tense::Doing => doing,
    }
    .to_owned();
    if word.starts_with(char::is_uppercase) {
        let first = changed[..1].to_uppercase();
        changed.replace_range(..1, &first);
    }
    if rest.is_empty() { changed } else { format!("{changed} {rest}") }
}

/// `Click “Save”` → `Clicked “Save”`.
pub fn past(step: &str) -> String {
    retense(step, Tense::Past)
}

/// `Press Ctrl+S` → `Pressing Ctrl+S`.
pub fn doing(step: &str) -> String {
    retense(step, Tense::Doing)
}

/// `Clicking Save` → `Click Save`: a step still to come.
pub fn next(step: &str) -> String {
    retense(step, Tense::Base)
}

/// The card's fixed parts, logical pixels: padding, header, gap, divider,
/// footer; and one row.
const PAD: f32 = 16.;
const HEADER: f32 = 38.;
const GAP: f32 = 10.;
const ROW: f32 = 26.;
const FOOTER: f32 = 44.;
pub const WIDTH: f32 = 380.;

/// The toast's height for `rows` rows.
pub fn height(rows: usize) -> f32 {
    PAD + HEADER + GAP + ROW * rows as f32 + 12. + 1. + FOOTER
}

/// The toast.
pub struct StepsToast {
    pub rows: Vec<(Mark, String)>,
    /// Who drives, once known.
    pub who: Option<Who>,
    /// The app driven: `Notepad`.
    pub app: String,
}

impl Render for StepsToast {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (name, task) = self
            .who
            .as_ref()
            .map_or_else(|| (SharedString::from("Flock"), SharedString::default()), |who| (who.name.clone(), who.task.clone()));
        let title = if task.is_empty() { name.to_string() } else { format!("{name} · {task}") };
        let header = v_flex()
            .h(px(HEADER))
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(title),
            )
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("computer · {}", self.app)));
        let rows = self.rows.iter().enumerate().map(|(ix, (mark, step))| {
            let glyph = match mark {
                Mark::Done => div().child(Icon::new(IconName::Check).size(px(14.)).text_color(t.status_done)),
                Mark::Now => div().size(px(8.)).rounded_full().bg(t.accent),
                Mark::Next => div().size(px(8.)).rounded_full().border_1().border_color(t.text_muted),
            };
            h_flex()
                .id(("drive-step", ix))
                .h(px(ROW))
                .gap(px(10.))
                .child(h_flex().w(px(14.)).flex_none().justify_center().child(glyph))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(13.))
                        .map(|text| match mark {
                            Mark::Done => text.text_color(t.text_secondary),
                            Mark::Now => text.text_color(t.text).font_weight(FontWeight::MEDIUM),
                            Mark::Next => text.text_color(t.text_muted),
                        })
                        .child(step.clone()),
                )
        });
        let open = self.who.as_ref().map(|who| (who.session.clone(), who.worker.clone()));
        let open_in_chat = div()
            .id("drive-open-in-chat")
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.accent)
            .cursor_pointer()
            .hover(|style| style.opacity(0.8))
            .child("Open in chat")
            .on_click(move |_, _, cx| {
                if let Some((session, worker)) = open.clone() {
                    crate::desktop_dock::DesktopDock::open_agent(session, worker, cx);
                }
            });
        card(&t)
            .size_full()
            .child(v_flex().px(px(PAD)).pt(px(PAD)).pb(px(12.)).gap(px(GAP)).child(header).child(v_flex().children(rows)))
            .child(div().h(px(1.)).bg(t.border))
            .child(
                h_flex()
                    .h(px(FOOTER))
                    .px(px(PAD))
                    .justify_between()
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child("Only this window · Esc to stop"))
                    .child(open_in_chat),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn plan(steps: &[&str]) -> Vec<String> {
        steps.iter().map(|step| (*step).to_owned()).collect()
    }

    #[test]
    fn steps_change_tense_by_their_first_word() {
        assert_eq!(past("Click in the text area"), "Clicked in the text area");
        assert_eq!(doing("Press Ctrl+S"), "Pressing Ctrl+S");
        assert_eq!(past("Type “Hello from Flock”"), "Typed “Hello from Flock”");
        assert_eq!(past("double-click e12"), "double-clicked e12");
        assert_eq!(doing("Go"), "Going");
        assert_eq!(past("Save as hello.txt"), "Saved as hello.txt");
        assert_eq!(past("Then do something"), "Then do something", "unknown verbs stay");
        assert_eq!(doing("Tick Accept discount codes"), "Ticking Accept discount codes");
        assert_eq!(past("Tick Accept discount codes"), "Ticked Accept discount codes");
        // A step in another form still takes the row's.
        assert_eq!(past("Clicking Save"), "Clicked Save");
        assert_eq!(next("Ticked Email a receipt"), "Tick Email a receipt");
        assert_eq!(doing("Read the total"), "Reading the total");
    }

    /// The computer reel's plan: each row in the plan's words, in the
    /// row's tense.
    #[test]
    fn a_plan_of_ticks_and_a_save_reads_in_its_own_words() {
        let mut log = StepLog::default();
        let steps = ["Tick Accept discount codes", "Tick Email a receipt", "Save"];
        log.begin("c1", "Click “Accept discount codes”", &plan(&steps));
        log.begin("c2", "Click “Email a receipt”", &plan(&steps[1..]));
        assert_eq!(
            log.rows(true),
            [
                (Mark::Done, "Ticked Accept discount codes".into()),
                (Mark::Now, "Ticking Email a receipt".into()),
                (Mark::Next, "Save".into()),
            ]
        );
        log.begin("c3", "Click “Save”", &plan(&steps[2..]));
        assert_eq!(log.rows(true)[2], (Mark::Now, "Saving".into()));
        assert_eq!(
            log.rows(false),
            [
                (Mark::Done, "Ticked Accept discount codes".into()),
                (Mark::Done, "Ticked Email a receipt".into()),
                (Mark::Done, "Saved".into()),
            ]
        );
    }

    #[test]
    fn the_plan_gives_now_and_next_and_ops_move_along_it() {
        let mut log = StepLog::default();
        log.begin("c1", "Click “Text”", &plan(&["Click in the text area", "Type “Hello”", "Press Ctrl+S", "Save as hello.txt"]));
        assert_eq!(
            log.rows(true),
            [
                (Mark::Now, "Clicking in the text area".into()),
                (Mark::Next, "Type “Hello”".into()),
                (Mark::Next, "Press Ctrl+S".into()),
                (Mark::Next, "Save as hello.txt".into()),
            ]
        );
        // The same op again (a pointer move) changes nothing.
        log.begin("c1", "Click “Text”", &[]);
        // An op without a plan takes the next planned step.
        log.begin("c2", "Type “Hello”", &[]);
        log.begin("c3", "Press Ctrl+S", &[]);
        assert_eq!(
            log.rows(true),
            [
                (Mark::Done, "Clicked in the text area".into()),
                (Mark::Done, "Typed “Hello”".into()),
                (Mark::Now, "Pressing Ctrl+S".into()),
                (Mark::Next, "Save as hello.txt".into()),
            ]
        );
        // Once it ended, the step is done.
        assert_eq!(log.rows(false)[2], (Mark::Done, "Pressed Ctrl+S".into()));
    }

    #[test]
    fn without_a_plan_each_op_is_its_own_step_and_a_new_plan_replaces_the_rest() {
        let mut log = StepLog::default();
        log.begin("c1", "Click “A”", &[]);
        log.begin("c2", "Click “B”", &plan(&["Click “B”", "Click “C”"]));
        log.begin("c3", "Scroll down", &plan(&["Scroll down"]));
        assert_eq!(
            log.rows(true),
            [(Mark::Done, "Clicked “A”".into()), (Mark::Done, "Clicked “B”".into()), (Mark::Now, "Scrolling down".into())]
        );
        for n in 4..10 {
            log.begin(&format!("c{n}"), &format!("Click “{n}”"), &[]);
        }
        let rows = log.rows(true);
        assert_eq!(rows.iter().filter(|(mark, _)| *mark == Mark::Done).count(), DONE_ROWS, "the latest done");
        assert_eq!(rows[DONE_ROWS - 1], (Mark::Done, "Clicked “8”".into()));
    }

    #[test]
    fn the_toast_grows_with_its_rows() {
        assert_eq!(height(4), 225.);
        assert_eq!(height(1) + 3. * ROW, height(4));
    }
}
