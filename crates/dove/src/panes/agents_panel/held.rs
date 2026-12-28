//! Inline held-changes banner for isolated subagents (`merge: "review"` or
//! merge conflicts) in [`super::task_view::TaskView`], plus shared helpers for
//! summarizing and opening held diffs in the Changes pane.

use dove_agent::isolation::HeldMerge;
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agents::{AgentSession, HeldMergeAction},
    changes::ChangeSet,
    kit::Btn,
    panes::PaneDeps,
    project::NoticeLevel,
    tasks,
    theme::{Tokens, with_alpha},
    workspace::notify,
};

/// Human-readable summary of one held isolated worker change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeldMergeSummary {
    pub worker: String,
    pub clean: bool,
    pub files: usize,
    pub added: usize,
    pub removed: usize,
    pub status_badge: &'static str,
    pub title: String,
    pub detail: String,
}

/// `"1 file"` or `"3 files"`.
pub(crate) fn files_label(count: usize) -> String {
    if count == 1 { "1 file".into() } else { format!("{count} files") }
}

/// Build display copy and badge metadata for one held merge.
pub(crate) fn summarize(held: &HeldMerge) -> HeldMergeSummary {
    let files = held.files.len();
    let counts = format!("{} · +{} −{}", files_label(files), held.added, held.removed);
    let (status_badge, title, detail) = if held.clean {
        ("review", format!("{} is ready for review", held.worker), format!("{counts} · held for review"))
    } else {
        (
            "conflict",
            format!("{}'s change conflicts with yours", held.worker),
            format!("{counts} · merge conflict · your tree is untouched"),
        )
    };
    HeldMergeSummary {
        worker: held.worker.clone(),
        clean: held.clean,
        files,
        added: held.added,
        removed: held.removed,
        status_badge,
        title,
        detail,
    }
}

/// The held merges visible in a task view: all of `session`'s held merges in
/// the lead chat (`agent_filter == None`), or only the inspected agent's held
/// merge when viewing a single worker's chat.
pub(crate) fn visible_held_merges(session: &AgentSession, agent_filter: Option<&str>) -> Vec<HeldMerge> {
    let held = session.held_merges();
    let Some(target) = agent_filter else {
        return held.to_vec();
    };
    let found = tasks::find_agent(session.subagents(), target);
    held.iter()
        .filter(|item| item.worker == target || found.is_some_and(|agent| item.worker == agent.name || item.worker == *agent.id))
        .cloned()
        .collect()
}

/// Optional summary heading when several workers have held changes at once.
pub(crate) fn card_heading(items: &[HeldMerge]) -> Option<String> {
    if items.len() <= 1 {
        return None;
    }
    let conflicts = items.iter().filter(|item| !item.clean).count();
    let reviews = items.len() - conflicts;
    Some(match (reviews, conflicts) {
        (_, 0) => format!("{} held changes ready for review", items.len()),
        (0, 1) => "1 merge conflict needs attention".into(),
        (0, n) => format!("{n} merge conflicts need attention"),
        (r, 1) => format!("{} held changes · {r} to review, 1 conflict", items.len()),
        (r, c) => format!("{} held changes · {r} to review, {c} conflicts", items.len()),
    })
}

/// Open `held` in the Changes diff pane (`ChangeSet::held`), matching the
/// Orchestration view's Review diff flow.
pub(crate) fn open_held_review(session: &Entity<AgentSession>, held: &HeldMerge, window: &mut Window, cx: &mut App) {
    let (Some(session_id), Some(agent_dir)) = (session.read(cx).session_id().cloned(), dove_agents::native::agent_dir()) else {
        notify(window, cx, NoticeLevel::Error, "No configuration folder for held changes");
        return;
    };
    let Some(workspace) = cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else {
        return;
    };
    let lead = session.downgrade();
    let set = cx.new(|cx| ChangeSet::held(agent_dir, session_id, held, lead, cx));
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_change_set(set, window, cx));
    });
}

/// Inline held-changes banner for `TaskView`; returns `None` when nothing is
/// held so the task UI stays completely unobtrusive.
pub(super) fn render_held_merges(session: &Entity<AgentSession>, agent_filter: Option<&str>, t: &Tokens, cx: &App) -> Option<AnyElement> {
    let items = visible_held_merges(session.read(cx), agent_filter);
    if items.is_empty() {
        return None;
    }
    Some(div().w_full().px(px(14.)).pb(px(10.)).child(render_held_card(session, &items, t, cx)).into_any_element())
}

fn render_held_card(session: &Entity<AgentSession>, items: &[HeldMerge], t: &Tokens, cx: &App) -> AnyElement {
    let any_conflict = items.iter().any(|item| !item.clean);
    let card_hue = if any_conflict { t.red } else { t.yellow };
    let heading = card_heading(items).map(|text| {
        h_flex()
            .w_full()
            .items_center()
            .gap(px(6.))
            .child(Icon::new(if any_conflict { IconName::TriangleAlert } else { IconName::GitMerge }).size(px(13.)).text_color(card_hue))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(SharedString::from(text)),
            )
    });

    let rows: Vec<AnyElement> = items
        .iter()
        .enumerate()
        .map(|(ix, held)| {
            let summary = summarize(held);
            let row_hue = if held.clean { t.yellow } else { t.red };
            let action = session.read(cx).held_merge_action(&held.worker);
            let busy = action.is_some();

            let review_btn = {
                let session = session.clone();
                let held_clone = held.clone();
                let id = SharedString::from(format!("held-merge-review-{}", held.worker));
                let sel = id.clone();
                let button = Btn::new(id, "Review").small().debug_selector(move || sel.to_string());
                let button = if !held.clean { button.primary() } else { button };
                button.on_click(move |_, window, cx| open_held_review(&session, &held_clone, window, cx))
            };
            let merge_btn = {
                let session = session.clone();
                let worker = held.worker.clone();
                let id = SharedString::from(format!("held-merge-apply-{worker}"));
                let sel = id.clone();
                let label = if action == Some(HeldMergeAction::Merging) { "Merging…" } else { "Merge" };
                let button = Btn::new(id, label).small().disabled(busy).debug_selector(move || sel.to_string());
                let button = if held.clean { button.primary() } else { button };
                button.on_click(move |_, window, cx| {
                    session.update(cx, |session, cx| session.settle_held_merge(&worker, true, window, cx));
                })
            };
            let discard_btn = {
                let session = session.clone();
                let worker = held.worker.clone();
                let id = SharedString::from(format!("held-merge-discard-{worker}"));
                let sel = id.clone();
                let label = if action == Some(HeldMergeAction::Discarding) { "Discarding…" } else { "Discard" };
                let button = Btn::new(id, label).small().disabled(busy).debug_selector(move || sel.to_string());
                let button = if !held.clean { button.danger() } else { button };
                button.on_click(move |_, window, cx| {
                    session.update(cx, |session, cx| session.settle_held_merge(&worker, false, window, cx));
                })
            };

            let badge = div()
                .flex_none()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(8.))
                .bg(with_alpha(row_hue, 0x29))
                .text_size(px(10.5))
                .line_height(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(row_hue)
                .whitespace_nowrap()
                .child(summary.status_badge);

            v_flex()
                .id(SharedString::from(format!("task-held-merge-{}", held.worker)))
                .w_full()
                .gap(px(4.))
                .when(ix > 0, |this| this.pt(px(8.)).border_t_1().border_color(with_alpha(card_hue, 0x26)))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            Icon::new(if held.clean { IconName::GitMerge } else { IconName::TriangleAlert })
                                .flex_none()
                                .size(px(13.))
                                .text_color(row_hue),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(SharedString::from(summary.title)),
                        )
                        .child(badge),
                )
                .child(
                    div()
                        .w_full()
                        .pl(px(19.))
                        .text_size(px(11.5))
                        .line_height(px(15.))
                        .text_color(t.text_secondary)
                        .child(SharedString::from(summary.detail)),
                )
                .child(
                    h_flex().w_full().flex_wrap().pl(px(19.)).pt(px(2.)).gap(px(6.)).child(review_btn).child(merge_btn).child(discard_btn),
                )
                .into_any_element()
        })
        .collect();

    v_flex()
        .id("task-held-merges")
        .w_full()
        .gap(px(8.))
        .py(px(8.))
        .px(px(10.))
        .rounded(px(8.))
        .bg(with_alpha(card_hue, 0x12))
        .border_1()
        .border_color(with_alpha(card_hue, 0x4d))
        .children(heading)
        .children(rows)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::path::PathBuf;

    use super::*;

    fn sample(worker: &str, clean: bool, files: &[&str], added: usize, removed: usize) -> HeldMerge {
        HeldMerge {
            worker: worker.to_string(),
            root: PathBuf::from("repo"),
            patch: PathBuf::from(format!("worktrees/s/{worker}.patch")),
            copy: PathBuf::from(format!("worktrees/s/{worker}")),
            files: files.iter().map(|file| (*file).to_string()).collect(),
            added,
            removed,
            clean,
        }
    }

    #[test]
    fn summarize_labels_review_and_conflict_cleanly() {
        let review = summarize(&sample("Parser", true, &["src/a.rs", "src/b.rs"], 14, 3));
        assert_eq!(review.status_badge, "review");
        assert_eq!(review.title, "Parser is ready for review");
        assert_eq!(review.detail, "2 files · +14 −3 · held for review");

        let conflict = summarize(&sample("Builder", false, &["src/lib.rs"], 5, 2));
        assert_eq!(conflict.status_badge, "conflict");
        assert_eq!(conflict.title, "Builder's change conflicts with yours");
        assert_eq!(conflict.detail, "1 file · +5 −2 · merge conflict · your tree is untouched");
    }

    #[test]
    fn card_heading_only_appears_for_multiple_held_workers() {
        let r1 = sample("W1", true, &["a.rs"], 1, 0);
        let r2 = sample("W2", true, &["b.rs"], 2, 0);
        let c1 = sample("W3", false, &["c.rs"], 3, 1);
        let c2 = sample("W4", false, &["d.rs"], 4, 2);

        assert_eq!(card_heading(&[]), None);
        assert_eq!(card_heading(std::slice::from_ref(&r1)), None);
        assert_eq!(card_heading(&[r1.clone(), r2]).as_deref(), Some("2 held changes ready for review"));
        assert_eq!(card_heading(&[r1, c1.clone()]).as_deref(), Some("2 held changes · 1 to review, 1 conflict"));
        assert_eq!(card_heading(&[c1, c2]).as_deref(), Some("2 merge conflicts need attention"));
    }

    #[test]
    fn visible_held_merges_filters_to_inspected_agent() {
        let cx = gpui_test::TestAppContext::single();
        let session = cx.update(|cx| {
            let session = cx.new(|_| crate::agents::tests::session());
            session.update(cx, |s, cx| {
                s.set_held_merges_for_test(vec![sample("Alpha", true, &["a.rs"], 3, 1), sample("Beta", false, &["b.rs"], 2, 2)], cx);
            });
            session
        });
        cx.update(|cx| {
            let s = session.read(cx);
            let all: Vec<String> = visible_held_merges(s, None).into_iter().map(|h| h.worker).collect();
            assert_eq!(all, vec!["Alpha", "Beta"]);
            let only_alpha: Vec<String> = visible_held_merges(s, Some("Alpha")).into_iter().map(|h| h.worker).collect();
            assert_eq!(only_alpha, vec!["Alpha"]);
            let none = visible_held_merges(s, Some("Gamma"));
            assert!(none.is_empty());
        });
    }

    #[test]
    fn held_card_buttons_stay_inside_card_bounds() {
        struct Card {
            width: f32,
            session: Entity<AgentSession>,
        }
        impl Render for Card {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let t = crate::theme::tokens(cx);
                let items = self.session.read(cx).held_merges().to_vec();
                let card = render_held_card(&self.session, &items, &t, cx);
                div().size_full().child(div().w(px(self.width)).child(card))
            }
        }

        for width in [625., 360., 300.] {
            let cx = gpui_test::TestAppContext::single();
            let session = cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::init(crate::theme::ThemeKey::dark(), cx);
                let session = cx.new(|_| crate::agents::tests::session());
                session.update(cx, |s, cx| {
                    s.set_held_merges_for_test(
                        vec![
                            sample("WorkerOne", true, &["src/a.rs", "src/b.rs"], 12, 4),
                            sample("WorkerTwo", false, &["src/lib.rs"], 3, 2),
                        ],
                        cx,
                    );
                });
                session
            });
            let window = cx.update(|cx| {
                cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Card { width, session }))
                    .expect("the test platform opens windows")
            });
            let mut vcx = gpui_test::VisualTestContext::from_window(window.into(), &cx);
            vcx.update(|window, cx| window.draw(cx).clear(cx));
            for selector in [
                "held-merge-review-WorkerOne",
                "held-merge-apply-WorkerOne",
                "held-merge-discard-WorkerOne",
                "held-merge-review-WorkerTwo",
                "held-merge-apply-WorkerTwo",
                "held-merge-discard-WorkerTwo",
            ] {
                let bounds = vcx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} should be drawn"));
                assert!(bounds.right() <= px(width - 8.), "width={width}: {selector} runs off the card, {bounds:?}");
            }
        }
    }
}
