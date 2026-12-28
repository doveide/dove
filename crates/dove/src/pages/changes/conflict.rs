//! A pull, merge or rebase that stopped on a conflict (frame "Changes tab ·
//! a pull with a conflict"): the files left to resolve and those merged
//! cleanly, the conflict with Keep yours, Keep theirs, Keep both and Combine
//! with AI, and the steps that finish it (resolve, check it builds, commit
//! the merge), or Cancel it.

use std::{ops::Range, path::Path, rc::Rc, sync::Arc};

use dove_git::sync::{MergeState, Region, conflict_regions, resolve_conflict};
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ChangesPage, ai,
    files::{ai_button, letter, link, section},
    model,
    side::report,
};
use crate::{
    kit::{Btn, Control as _, section_label},
    panes::{diff_surface::compute::Highlights, file_icon, language_for},
    theme::{Tokens, tokens, with_alpha},
};

/// AI's resolution of the conflict shown, with its syntax colours. It is
/// for `path`'s first conflict as it was then (`conflict`, its lines with
/// the markers): one changed since is not resolved with it.
#[derive(Clone)]
pub enum Combined {
    Running { path: String },
    Done { why: String, lines: Vec<String>, colors: Arc<Highlights>, conflict: String },
    Failed(SharedString),
}

#[derive(Default)]
pub struct ConflictState {
    pub picked: Option<String>,
    pub combined: Option<Combined>,
    /// The picked file as last shown, kept so it is coloured once per change.
    shown: Option<Rc<Shown>>,
    /// "Check it builds" started this build run; following it redraws the
    /// step with how it went, without leaving Changes.
    checking: Option<(u64, Subscription)>,
}

/// A conflicted file as the view shows it.
struct Shown {
    path: String,
    stamp: Option<(Option<std::time::SystemTime>, u64)>,
    readable: bool,
    source: String,
    regions: Vec<Region>,
    lines: Vec<Option<ShownLine>>,
    /// Each conflict's first line number.
    firsts: Vec<usize>,
    colors: Highlights,
}

/// Where one line of the file is shown: its number, and its bytes in the
/// text that was coloured.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ShownLine {
    number: usize,
    bytes: Range<usize>,
}

impl ChangesPage {
    pub(super) fn render_conflict(&mut self, root: &Path, merge: &MergeState, _: &mut Window, cx: &mut Context<Self>) -> [AnyElement; 3] {
        let t = tokens(cx);
        if self.conflict.picked.as_ref().is_none_or(|picked| !merge.conflicts.contains(picked)) {
            self.conflict.picked = merge.conflicts.first().cloned();
            self.conflict.combined = None;
        }
        let theirs = if merge.author.is_empty() {
            "Theirs".to_string()
        } else {
            format!("{}'s", merge.author.split_whitespace().next().unwrap_or("Theirs"))
        };
        let left_count = merge.conflicts.len();
        // Every file the merge stopped on, those resolved since included.
        let stopped_on: Vec<&String> =
            merge.conflicted.iter().chain(merge.conflicts.iter().filter(|path| !merge.conflicted.contains(path))).collect();
        let first = stopped_on.first().map(|path| model::name_and_folder(path).0).unwrap_or_default();
        let resolved = left_count == 0;
        // Pulling with Rebase (Settings › Git and GitHub) stops on a commit
        // of yours: it finishes by going on, not with a merge commit.
        let (finish, finish_short, finishing, finish_note) = if let Some(command) = merge.picking {
            if command == "revert" {
                ("Commit the revert", "Commit revert", "Committing the revert", "Message is written for you.")
            } else {
                ("Commit the cherry-pick", "Commit cherry-pick", "Committing the cherry-pick", "The commit keeps its message.")
            }
        } else if merge.am {
            ("Continue applying the patches", "Continue", "Continuing with the patches", "The patch keeps its message.")
        } else if merge.rebase {
            ("Continue the rebase", "Continue rebase", "Continuing the rebase", "Your commit keeps its message.")
        } else {
            ("Commit the merge", "Commit merge", "Committing the merge", "Message is written for you.")
        };
        // What stopped, in words: a pull, a merge or rebase of your own, or
        // patches applied with `git am`.
        let (what, title) = if merge.pull {
            ("pull", "Pull")
        } else if let Some(command) = merge.picking {
            if command == "revert" { ("revert", "Revert") } else { ("cherry-pick", "Cherry-pick") }
        } else if merge.am {
            ("patch", "Patch")
        } else if merge.rebase {
            ("rebase", "Rebase")
        } else {
            ("merge", "Merge")
        };
        let resolved_note = if merge.pull || merge.rebase || merge.am || merge.picking.is_some() {
            format!("{finish} to finish the {what}.")
        } else {
            format!("{finish} to finish.")
        };

        // Left.
        let mut left = div().flex().flex_col().size_full().bg(t.chrome_bg).child(self.render_branch_header(false, &t, cx)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .py(px(10.))
                .px(px(14.))
                .bg(with_alpha(if resolved { t.green } else { t.red }, 0x14))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            Icon::new(if resolved { IconName::CircleCheck } else { IconName::TriangleAlert })
                                .size(px(12.))
                                .text_color(if resolved { t.green } else { t.red }),
                        )
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(match left_count {
                            0 => "Conflicts resolved".to_string(),
                            1 => format!("{title} paused: 1 conflict"),
                            n => format!("{title} paused: {n} conflicts"),
                        })),
                )
                .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(if resolved {
                    format!("Every conflict is resolved. {resolved_note}")
                } else {
                    format!(
                        "{} changed the same lines as you in {first}. Pick what to keep, then finish the {what}.",
                        theirs.trim_end_matches("'s")
                    )
                }))
                .child(
                    div().flex().child(div().flex_1()).child(
                        link(
                            "changes-cancel-pull",
                            format!("Cancel the {what}"),
                            t.text_secondary,
                            &t,
                            cx.listener(move |this, _, window, cx| this.ask_cancel_merge(what, window, cx)),
                        )
                        .text_size(px(12.)),
                    ),
                ),
        );
        left = left.child(section(
            if resolved {
                section_label(format!("Resolved · {}", stopped_on.len()), t.green)
            } else {
                section_label(format!("Conflicts · {left_count}"), t.red)
            },
            None,
        ));
        for path in stopped_on.iter().copied() {
            let open = merge.conflicts.contains(path);
            let selected = self.conflict.picked.as_ref() == Some(path);
            let (name, folder) = model::name_and_folder(path);
            let pick = path.clone();
            left = left.child(
                div().px(px(6.)).child(
                    div()
                        .id(SharedString::from(format!("conflict:{path}")))
                        .control(
                            accesskit::Role::ListItem,
                            if open { format!("{path}, conflicts left") } else { format!("{path}, resolved") },
                            &t,
                        )
                        .aria_selected(selected)
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .h(px(26.))
                        .pl(px(10.))
                        .pr(px(8.))
                        .rounded(px(6.))
                        .when(open, |this| this.cursor_pointer())
                        .when(selected, |this| this.bg(with_alpha(t.blue, 0x24)))
                        .when(open, |this| {
                            this.on_click(cx.listener(move |this, _, _, cx| {
                                this.conflict.picked = Some(pick.clone());
                                this.conflict.combined = None;
                                cx.notify();
                            }))
                        })
                        .child(
                            Icon::new(if open { IconName::TriangleAlert } else { IconName::CircleCheck })
                                .size(px(12.))
                                .text_color(if open { t.red } else { t.green }),
                        )
                        .child(file_icon(&root.join(path), t.text_secondary, &t).size(px(14.)))
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(folder))
                        .child(div().flex_1())
                        .child(if open {
                            div().text_size(px(11.5)).text_color(t.red).child(match conflicts_in(root, path) {
                                0 => "not resolved".to_string(),
                                n => format!("{n} left"),
                            })
                        } else {
                            div().text_size(px(11.5)).text_color(t.green).child("resolved")
                        }),
                ),
            );
        }
        left = left.child(section(
            section_label(
                format!("Merged cleanly · {}", merge.merged.iter().filter(|(path, _)| !stopped_on.contains(&path)).count()),
                t.text_muted,
            ),
            None,
        ));
        // As the file tree lists them: folders first.
        let mut merged: Vec<&(String, char)> = merge.merged.iter().filter(|(path, _)| !stopped_on.contains(&path)).collect();
        merged.sort_by(|a, b| crate::changes::tree_order(&a.0, &b.0));
        for (path, kind) in merged {
            let (name, folder) = model::name_and_folder(path);
            let kind = match kind {
                'A' => dove_git::ChangeKind::Added,
                'D' => dove_git::ChangeKind::Deleted,
                _ => dove_git::ChangeKind::Modified,
            };
            left = left.child(
                div().px(px(6.)).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .h(px(26.))
                        .pl(px(10.))
                        .pr(px(8.))
                        .child(file_icon(&root.join(path), t.text_secondary, &t).size(px(14.)))
                        .child(div().text_size(px(12.5)).text_color(t.text).child(name))
                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(folder))
                        .child(div().flex_1())
                        .child(letter(kind, &t)),
                ),
            );
        }

        // Middle.
        let middle = match self.conflict.picked.clone() {
            Some(path) => self.render_conflict_file(root, &path, &theirs, merge, &t, cx),
            None => div()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .bg(t.panel_bg)
                .child(super::files::empty_note(
                    IconName::CircleCheck,
                    with_alpha(t.green, 0x1f),
                    t.green,
                    "Every conflict is resolved",
                    &resolved_note,
                    240.,
                    &t,
                ))
                .into_any_element(),
        };

        // Right: finishing the pull (or merge, or rebase).
        let step = |n: usize, title: String, note: &str, active: bool, t: &Tokens| {
            div()
                .flex()
                .gap(px(10.))
                .py(px(8.))
                .px(px(14.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(20.))
                        .rounded(px(10.))
                        .bg(if active { t.accent } else { t.surface_active })
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if active { t.on_accent } else { t.text_muted })
                        .child(n.to_string()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).text_color(if active { t.text } else { t.text_muted }).child(title))
                        .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(note.to_string())),
                )
        };
        let total = stopped_on.len().max(left_count).max(1);
        let worker_prompt = format!(
            "A {what} stopped on conflicts in {}. Resolve them keeping what both sides meant, mark them resolved with `git add`, and don't commit.",
            merge.conflicts.join(", ")
        );
        let check_note = self.check_note(cx);
        let right =
            div()
                .flex()
                .flex_col()
                .size_full()
                .bg(t.chrome_bg)
                .child(div().flex().flex_none().items_center().h(px(44.)).px(px(14.)).border_b_1().border_color(t.border_subtle).child(
                    div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(format!("Finish the {what}")),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .py(px(6.))
                        .child(step(
                            1,
                            if total == 1 {
                                format!("Resolve the conflict in {first}")
                            } else {
                                format!("Resolve the conflicts in {total} files")
                            },
                            &format!("{} of {total} done", total - left_count),
                            !resolved,
                            &t,
                        ))
                        .child(
                            div()
                                .id("changes-check-builds")
                                .control(accesskit::Role::Button, "Check it builds", &t)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| this.check_builds(cx)))
                                .child(step(2, "Check it builds".into(), &check_note, false, &t)),
                        )
                        .child(step(3, finish.into(), finish_note, resolved, &t)),
                )
                .child(
                    div()
                        .id("changes-let-worker")
                        .control(accesskit::Role::Button, "Let Worker resolve it", &t)
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .py(px(10.))
                        .px(px(14.))
                        .border_t_1()
                        .border_color(t.border_subtle)
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .on_click(cx.listener(move |this, _, window, cx| this.give(worker_prompt.clone(), window, cx)))
                        .child(Icon::new(IconName::Pencil).size(px(13.)).text_color(t.pink))
                        .child(div().flex_1().text_size(px(12.5)).text_color(t.text).child("Let Worker resolve it"))
                        .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted)),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .p(px(12.))
                        .border_t_1()
                        .border_color(t.border_subtle)
                        .child(div().flex_1().text_size(px(11.5)).text_color(t.text_muted).child(if resolved {
                            "Ready to finish".to_string()
                        } else if left_count == 1 {
                            "Resolve 1 conflict first".to_string()
                        } else {
                            format!("Resolve {left_count} conflicts first")
                        }))
                        .child(if resolved {
                            Btn::new("changes-commit-merge", finish_short)
                                .primary()
                                .large()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_git(finishing, |root| dove_git::sync::finish_merge(&root).map(drop), report, window, cx)
                                }))
                                .into_any_element()
                        } else {
                            // Not yet: a grey button, as the design draws it.
                            div()
                                .flex()
                                .items_center()
                                .h(px(25.))
                                .px(px(12.))
                                .rounded(px(7.))
                                .bg(t.surface_active)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text_muted)
                                .child(finish_short)
                                .into_any_element()
                        }),
                );
        [left.into_any_element(), middle, right.into_any_element()]
    }

    fn render_conflict_file(
        &mut self,
        root: &Path,
        path: &str,
        theirs: &str,
        merge: &MergeState,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // A file that isn't text (or can't be read) shows no conflict.
        // Cache the read, regions, and syntax colours by `(modified, len)` so
        // renders (hover, scroll, keystrokes) don't re-read disk every frame.
        let file_path = root.join(path);
        let stamp = std::fs::metadata(&file_path).ok().map(|meta| (meta.modified().ok(), meta.len()));
        if self.conflict.shown.as_ref().is_none_or(|shown| shown.path != path || shown.stamp != stamp || stamp.is_none()) {
            let read = std::fs::read_to_string(&file_path);
            let readable = read.is_ok();
            let text = read.unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            let regions = conflict_regions(&text);
            let (colored, shown_lines, firsts) = without_markers(&lines, &regions);
            let colors = Highlights::new(&colored, language_for(Path::new(path)), &cx.theme().highlight_theme);
            self.conflict.shown =
                Some(Rc::new(Shown { path: path.to_string(), stamp, readable, source: text, regions, lines: shown_lines, firsts, colors }));
        }
        let Some(shown) = self.conflict.shown.clone() else { return div().into_any_element() };
        let readable = shown.readable;
        let lines: Vec<&str> = shown.source.lines().collect();
        let regions = &shown.regions;
        let left = regions.iter().filter(|region| matches!(region, Region::Conflict { .. })).count();
        let (name, _) = model::name_and_folder(path);
        let open = root.join(path);
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(44.))
            .pl(px(14.))
            .pr(px(12.))
            .bg(t.chrome_bg)
            .border_b_1()
            .border_color(t.border_subtle)
            .child(file_icon(&open, t.text_secondary, t).size(px(14.)))
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(name))
            .child(div().text_size(px(12.)).text_color(t.red).child(match left {
                0 => "Not marked resolved".to_string(),
                1 => "1 conflict left".to_string(),
                n => format!("{n} conflicts left"),
            }))
            .child(div().flex_1())
            .child(
                link(
                    "changes-open-conflict",
                    "Open in editor",
                    t.text_secondary,
                    t,
                    cx.listener(move |this, _, window, cx| this.open_in_editor(open.clone(), 0, window, cx)),
                )
                .text_size(px(12.)),
            );
        let code = |range: Range<usize>, bg: Option<Hsla>| {
            div().flex().flex_col().children(range.filter_map(|ix| {
                let line = shown.lines.get(ix)?.as_ref()?;
                Some(code_row(line.number, lines[ix], &shown.colors, line.bytes.start, bg, t))
            }))
        };
        let mut body = div().id("changes-conflict").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().pt(px(8.));
        if left == 0 {
            body = body.child(self.render_unmarked(path, merge, readable, t, cx));
        }
        let mut first = true;
        for region in regions {
            match region {
                Region::Clean(range) => {
                    // Only the lines near a conflict: the six before the
                    // first one, the three after each.
                    let near = if first {
                        range.end.saturating_sub(6).max(range.start)..range.end
                    } else {
                        range.start..(range.start + 3).min(range.end)
                    };
                    body = body.child(code(near, None));
                }
                Region::Conflict { ours, theirs: their_lines, .. } if first => {
                    first = false;
                    // Keep both keeps the lines in the file's order.
                    let both: Vec<String> =
                        lines[ours.clone()].iter().chain(&lines[their_lines.clone()]).map(|line| line.to_string()).collect();
                    // A rebase writes the upstream's lines first: yours are the second.
                    let (ours, their_lines) = merge.sides(ours.clone(), their_lines.clone());
                    let mine: Vec<String> = lines[ours.clone()].iter().map(|line| line.to_string()).collect();
                    let other: Vec<String> = lines[their_lines.clone()].iter().map(|line| line.to_string()).collect();
                    let first_number = shown.firsts.first().copied().unwrap_or(1);
                    let side = |hue: Hsla,
                                who: String,
                                note: String,
                                label: String,
                                keep: Vec<String>,
                                range: Range<usize>,
                                id: &'static str,
                                cx: &mut Context<Self>| {
                        let path = path.to_string();
                        div()
                            .flex()
                            .flex_col()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(with_alpha(hue, 0x59))
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .h(px(30.))
                                    .pl(px(12.))
                                    .pr(px(8.))
                                    .bg(with_alpha(hue, 0x1f))
                                    .child(div().size(px(7.)).rounded(px(4.)).bg(hue))
                                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(who))
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(note))
                                    .child(div().flex_1())
                                    .child(Btn::new(id, label).on_click(cx.listener(move |this, _, window, cx| {
                                        this.resolve_with(path.clone(), keep.clone(), None, window, cx)
                                    }))),
                            )
                            .child(code(range, Some(with_alpha(hue, 0x0d))))
                    };
                    let branch = self.deps.project.read(cx).git().map(|git| git.branch.name.clone()).unwrap_or_default();
                    let combine_path = path.to_string();
                    let keep_both_path = path.to_string();
                    let mut block = div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .py(px(8.))
                        .px(px(14.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Pick what to keep"),
                                )
                                .child(div().flex_1())
                                .child(Btn::new("changes-keep-both", "Keep both").on_click(cx.listener(move |this, _, window, cx| {
                                    this.resolve_with(keep_both_path.clone(), both.clone(), None, window, cx)
                                })))
                                .child(ai_button(
                                    "changes-combine",
                                    "Combine with AI",
                                    t,
                                    cx.listener(move |this, _, window, cx| this.combine(combine_path.clone(), window, cx)),
                                )),
                        )
                        .child(side(t.blue, "Yours".into(), branch, "Keep yours".into(), mine, ours, "changes-keep-yours", cx))
                        .child(side(
                            t.yellow,
                            theirs.to_string(),
                            format!(
                                "{} · {}",
                                merge.theirs.split('/').next().unwrap_or("origin"),
                                model::ago(Self::now_unix().saturating_sub(merge.time))
                            ),
                            format!("Keep {theirs}"),
                            other,
                            their_lines,
                            "changes-keep-theirs",
                            cx,
                        ));
                    if let Some(combined) = self.conflict.combined.clone() {
                        block = block.child(self.render_combined(path, combined, first_number, t, cx));
                    }
                    body = body.child(block);
                }
                Region::Conflict { lines: range, .. } => body = body.child(code(range.clone(), Some(with_alpha(t.red, 0x0d)))),
            }
        }
        div().flex().flex_col().size_full().bg(t.panel_bg).child(header).child(body).into_any_element()
    }

    fn render_combined(&self, path: &str, combined: Combined, first_number: usize, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let card = div().flex().flex_col().rounded(px(8.)).border_1().border_color(with_alpha(t.purple, 0x73)).overflow_hidden();
        let head = |why: String| {
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .h(px(32.))
                .pl(px(12.))
                .pr(px(8.))
                .bg(with_alpha(t.purple, 0x1f))
                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Both changes, combined"))
                .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(why))
                .child(div().flex_1())
        };
        match combined {
            Combined::Running { .. } => card.child(head("writing\u{2026}".into())),
            Combined::Failed(error) => card.child(head(error.to_string())),
            Combined::Done { why, lines, colors, conflict } => {
                let (edit_path, use_path, keep) = (path.to_string(), path.to_string(), lines.clone());
                let edit_line = first_number.saturating_sub(1) as u32;
                let mut at = 0;
                let rows: Vec<Div> = lines
                    .iter()
                    .enumerate()
                    .map(|(offset, line)| {
                        let row = code_row(first_number + offset, line, &colors, at, Some(with_alpha(t.purple, 0x0d)), t);
                        at += line.len() + 1;
                        row
                    })
                    .collect();
                card.child(
                    head(why)
                        .child(Btn::new("changes-combined-edit", "Edit").on_click(cx.listener(move |this, _, window, cx| {
                            let open = this.root.clone().unwrap_or_default().join(&edit_path);
                            this.open_in_editor(open, edit_line, window, cx)
                        })))
                        .child(Btn::new("changes-combined-use", "Use this").primary().on_click(cx.listener(move |this, _, window, cx| {
                            this.resolve_with(use_path.clone(), keep.clone(), Some(conflict.clone()), window, cx)
                        }))),
                )
                .child(div().flex().flex_col().children(rows))
            }
        }
    }

    /// Check it builds: the project's check runs here, the step saying how
    /// it goes, so the merge steps stay in view.
    fn check_builds(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        crate::panes::build::start(dove_build::Job::Check, root, cx);
        let Some(id) = crate::panes::build::running_id(cx) else { return };
        let builds = crate::panes::build::builds(cx);
        let follow = cx.observe(&builds, |_, _, cx| cx.notify());
        self.conflict.checking = Some((id, follow));
        cx.notify();
    }

    /// What "Check it builds" says under it: what it does, or how the check
    /// it started is going.
    fn check_note(&self, cx: &mut Context<Self>) -> String {
        const IDLE: &str = "Runs cargo check. Optional.";
        let Some((id, _)) = &self.conflict.checking else { return IDLE.into() };
        let builds = crate::panes::build::builds(cx);
        let builds = builds.read(cx);
        let Some(run) = builds.run().filter(|run| run.id == *id) else { return IDLE.into() };
        let errors = run.reported().iter().filter(|problem| problem.severity == dove_build::Severity::Error).count();
        check_text(run.outcome(), run.steps(), run.was_stopped(), errors)
    }

    /// A conflicted file with no conflict markers: deleted on one side and
    /// changed on the other, not text, or fixed by hand in the editor. Git
    /// lists it as unmerged until it is marked resolved.
    fn render_unmarked(&self, path: &str, merge: &MergeState, readable: bool, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let (name, _) = model::name_and_folder(path);
        let who = merge.author.split_whitespace().next().unwrap_or("the other side");
        let deleted = merge.deleted.iter().find(|(deleted, _)| deleted == path).map(|(_, by_you)| *by_you);
        let note = match deleted {
            Some(true) => format!("You deleted {name}, and {who} changed it."),
            Some(false) => format!("{name} was deleted by {who}, and you changed it."),
            None if readable => format!("No conflict markers are left in {name}. Check it is what you want, then mark it resolved."),
            None => format!("{name} can't be shown here as text. Make it the version you want, then mark it resolved."),
        };
        let (keep_path, delete_path) = (path.to_string(), path.to_string());
        let buttons = div().flex().items_center().gap(px(6.)).child(div().flex_1());
        let buttons = match deleted {
            // The file on disk is the side that changed it.
            Some(by_you) => buttons
                .child(
                    Btn::new("changes-keep-file", if by_you { format!("Keep {who}'s") } else { "Keep yours".to_string() })
                        .on_click(cx.listener(move |this, _, window, cx| this.settle(keep_path.clone(), false, window, cx))),
                )
                .child(
                    Btn::new("changes-delete-file", "Delete")
                        .on_click(cx.listener(move |this, _, window, cx| this.settle(delete_path.clone(), true, window, cx))),
                ),
            None => buttons.child(
                Btn::new("changes-mark-resolved", "Mark as resolved")
                    .primary()
                    .on_click(cx.listener(move |this, _, window, cx| this.settle(keep_path.clone(), false, window, cx))),
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .py(px(8.))
            .px(px(14.))
            .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(note))
            .child(buttons)
    }

    /// Mark `path` resolved as it is on disk, or resolve it by deleting it.
    fn settle(&mut self, path: String, delete: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.run_git(
            if delete { "Deleting" } else { "Resolving" },
            move |root| {
                if delete {
                    dove_git::sync::resolve_by_deleting(&root, &path)?;
                    return Ok(None);
                }
                dove_git::sync::mark_resolved(&root, &path)?;
                Ok(Some(root.join(&path)))
            },
            |this, result: anyhow::Result<Option<std::path::PathBuf>>, window, cx| match result {
                Ok(file) => {
                    if let Some(file) = file {
                        crate::lsp::written(&file, cx);
                    }
                }
                Err(error) => report(this, Err::<(), _>(error), window, cx),
            },
            window,
            cx,
        );
    }

    /// Cancel asks first: what was resolved so far is lost with it.
    fn ask_cancel_merge(&mut self, what: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let asked = crate::chrome::confirm::Confirm::new(format!("Cancel the {what}?"))
            .detail(format!("Everything goes back to how it was before the {what}, and the conflicts you resolved so far are lost."))
            .danger(format!("Cancel the {what}"))
            .cancel("Keep resolving")
            .ask(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if asked.await == Some(0) {
                let _ = this.update_in(cx, |this, window, cx| this.cancel_merge(what, window, cx));
            }
        })
        .detach();
    }

    /// Cancel the stopped pull, merge or rebase: everything goes back to
    /// before it, and servers check the files it had stopped on again.
    fn cancel_merge(&mut self, what: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let stopped_on: Vec<String> = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.merge.as_ref())
            .map(|merge| merge.conflicted.iter().chain(&merge.conflicts).cloned().collect())
            .unwrap_or_default();
        self.run_git(
            &format!("Cancelling the {what}"),
            |root| dove_git::sync::abort_merge(&root).map(|()| root),
            move |this, result, window, cx| match result {
                Ok(root) => {
                    for path in &stopped_on {
                        crate::lsp::written(&root.join(path), cx);
                    }
                }
                Err(error) => report(this, Err::<(), _>(error), window, cx),
            },
            window,
            cx,
        );
    }

    /// Replace the file's first conflict with `lines`; with none left, the
    /// file is marked resolved. With `expected`, only while that conflict
    /// still has those lines.
    fn resolve_with(&mut self, path: String, lines: Vec<String>, expected: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.conflict.combined = None;
        self.run_git(
            "Resolving",
            move |root| {
                let file = root.join(&path);
                let text = std::fs::read_to_string(&file)?;
                if expected.is_some_and(|expected| first_conflict(&text).is_none_or(|(_, now)| now != expected)) {
                    anyhow::bail!("This conflict in {path} changed since it was combined: combine it again.");
                }
                let kept: Vec<&str> = lines.iter().map(String::as_str).collect();
                let resolved = resolve_conflict(&text, 0, &kept).ok_or_else(|| anyhow::anyhow!("{path} has no conflict left"))?;
                std::fs::write(&file, &resolved)?;
                if !conflict_regions(&resolved).iter().any(|region| matches!(region, Region::Conflict { .. })) {
                    dove_git::sync::mark_resolved(&root, &path)?;
                }
                Ok(file)
            },
            // What a server said about the markers goes once it checks again.
            |this, result: anyhow::Result<std::path::PathBuf>, window, cx| match result {
                Ok(file) => crate::lsp::written(&file, cx),
                Err(error) => report(this, Err::<(), _>(error), window, cx),
            },
            window,
            cx,
        );
    }

    /// Combine with AI: one version that keeps both sides' intent.
    fn combine(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Some(merge) = self.snapshot.as_ref().and_then(|snapshot| snapshot.merge.clone()) else { return };
        let theirs = merge.author.clone();
        let theme = cx.theme().highlight_theme.clone();
        self.conflict.combined = Some(Combined::Running { path: path.clone() });
        let asked = path.clone();
        let job = cx.background_executor().spawn(async move {
            if crate::ai::never_send(Some(&root), &root.join(&path)) {
                return Err(crate::ai::NEVER_SENT.to_string());
            }
            let text = std::fs::read_to_string(root.join(&path)).map_err(|error| error.to_string())?;
            let lines: Vec<&str> = text.lines().collect();
            let Some((Region::Conflict { lines: span, ours, theirs: other, .. }, conflict)) = first_conflict(&text) else {
                return Err("There is no conflict left in this file.".to_string());
            };
            let (ours, other) = merge.sides(ours, other);
            let join = |range: Range<usize>| lines[range].join("\n");
            let before = join(span.start.saturating_sub(8)..span.start);
            let after = join(span.end..(span.end + 8).min(lines.len()));
            let prompt = ai::combine_prompt(&path, &before, &join(ours), &theirs, &join(other), &after);
            let answer = dove_agents::native::complete(ai::ROLE, ai::COMBINE_SYSTEM, &prompt).map_err(|error| format!("{error:#}"))?;
            let (why, combined) = ai::combined(&answer).ok_or_else(|| "The answer had no combined lines.".to_string())?;
            let colors = Highlights::new(&combined.join("\n"), language_for(Path::new(&path)), &theme);
            Ok((why, combined, Arc::new(colors), conflict))
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = job.await;
            let _ = this.update(cx, |this, cx| {
                // Only while this file's combining is still shown: another
                // file picked or the conflict resolved since drops it.
                if !matches!(&this.conflict.combined, Some(Combined::Running { path }) if *path == asked) {
                    return;
                }
                this.conflict.combined = Some(match answer {
                    Ok((why, lines, colors, conflict)) => Combined::Done { why, lines, colors, conflict },
                    Err(error) => Combined::Failed(error.into()),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

/// The first conflict in `text`, and its lines with the markers.
fn first_conflict(text: &str) -> Option<(Region, String)> {
    let region = conflict_regions(text).into_iter().find(|region| matches!(region, Region::Conflict { .. }))?;
    let Region::Conflict { lines, .. } = &region else { return None };
    let conflict = text.lines().skip(lines.start).take(lines.len()).collect::<Vec<_>>().join("\n");
    Some((region, conflict))
}

/// How many conflicts `path` still has. The list asks on every redraw of
/// the page (a hover, a key): a file is read again only when its size or
/// modified time moved.
fn conflicts_in(root: &Path, path: &str) -> usize {
    type Counted = std::collections::HashMap<std::path::PathBuf, (Option<std::time::SystemTime>, u64, usize)>;
    std::thread_local! {
        static COUNTED: std::cell::RefCell<Counted> = Default::default();
    }
    let file = root.join(path);
    let Ok(meta) = std::fs::metadata(&file) else { return 0 };
    let stamp = (meta.modified().ok(), meta.len());
    if let Some(count) = COUNTED
        .with(|counted| counted.borrow().get(&file).filter(|(modified, len, _)| (*modified, *len) == stamp).map(|(_, _, count)| *count))
    {
        return count;
    }
    let count = std::fs::read_to_string(&file)
        .map_or(0, |text| conflict_regions(&text).iter().filter(|region| matches!(region, Region::Conflict { .. })).count());
    COUNTED.with(|counted| counted.borrow_mut().insert(file, (stamp.0, stamp.1, count)));
    count
}

/// A conflicted file without git's markers (and the base lines diff3 adds):
/// both sides' lines in order, as one text to colour; where each line of
/// the file went (none for a marker); and each conflict's first number.
/// Numbers count no marker; their side is numbered from where the conflict
/// starts, as yours is, since either takes those lines' place.
fn without_markers(lines: &[&str], regions: &[Region]) -> (String, Vec<Option<ShownLine>>, Vec<usize>) {
    let mut text = String::new();
    let mut shown = vec![None; lines.len()];
    let mut firsts = Vec::new();
    let mut count = 0;
    let mut push = |ix: usize, number: usize, text: &mut String| {
        let start = text.len();
        text.push_str(lines[ix]);
        shown[ix] = Some(ShownLine { number, bytes: start..text.len() });
        text.push('\n');
    };
    for region in regions {
        match region {
            Region::Clean(range) => {
                for ix in range.clone() {
                    count += 1;
                    push(ix, count, &mut text);
                }
            }
            Region::Conflict { ours, theirs, .. } => {
                let first = count + 1;
                firsts.push(first);
                for ix in ours.clone() {
                    count += 1;
                    push(ix, count, &mut text);
                }
                for (offset, ix) in theirs.clone().enumerate() {
                    count += 1;
                    push(ix, first + offset, &mut text);
                }
            }
        }
    }
    (text, shown, firsts)
}

/// One line of code with its number; `at` is where the line starts in the
/// text `colors` coloured.
fn code_row(number: usize, text: &str, colors: &Highlights, at: usize, bg: Option<Hsla>, t: &Tokens) -> Div {
    let body = div().whitespace_nowrap().font_family(t.mono_font.clone()).text_size(px(12.5)).text_color(t.code_text);
    let body = if text.contains('\t') || colors.is_empty() {
        body.child(text.replace('\t', "    "))
    } else {
        let range = at..at + text.len();
        let spans: Vec<(Range<usize>, HighlightStyle)> = colors
            .within(&range)
            .iter()
            .filter_map(|(span, style)| {
                let start = (span.start as usize).max(range.start) - range.start;
                let end = (span.end as usize).min(range.end) - range.start;
                (start < end && text.is_char_boundary(start) && text.is_char_boundary(end)).then_some((start..end, *style))
            })
            .collect();
        body.child(StyledText::new(SharedString::from(text.to_string())).with_highlights(spans))
    };
    div()
        .flex()
        .items_center()
        .h(px(20.))
        .when_some(bg, |this, bg| this.bg(bg))
        .child(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .w(px(44.))
                .pr(px(12.))
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .text_color(t.text_faint)
                .child(number.to_string()),
        )
        .child(body)
}

/// How a check is going, for the step that started it: running (no
/// `outcome` yet, `steps` done of all when known), built, stopped, or
/// failed with `errors` errors.
fn check_text(outcome: Option<bool>, steps: Option<(u32, Option<u32>)>, stopped: bool, errors: usize) -> String {
    match outcome {
        None => match steps {
            Some((done, Some(all))) => format!("Checking\u{2026} {done} of {all}"),
            _ => "Checking\u{2026}".into(),
        },
        Some(true) => "It builds.".into(),
        Some(false) if stopped => "The check was stopped.".into(),
        Some(false) => match errors {
            0 => "It doesn't build. See Problems.".into(),
            1 => "It doesn't build: 1 error. See Problems.".into(),
            n => format!("It doesn't build: {n} errors. See Problems."),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn markers_are_left_out_and_their_side_numbered_from_the_conflict() {
        let lines = ["a", "<<<<<<< HEAD", "x", "y", "||||||| base", "w", "=======", "z", ">>>>>>> origin/main", "b"];
        let regions = conflict_regions(&lines.join("\n"));
        let (text, shown, firsts) = without_markers(&lines, &regions);
        assert_eq!(text, "a\nx\ny\nz\nb\n");
        let numbers: Vec<Option<usize>> = shown.iter().map(|line| line.as_ref().map(|line| line.number)).collect();
        assert_eq!(numbers, [Some(1), None, Some(2), Some(3), None, None, None, Some(2), None, Some(5)]);
        assert_eq!(firsts, [2]);
        // A line's bytes are its own in the coloured text.
        let z = shown[7].clone().unwrap().bytes;
        assert_eq!(&text[z], "z");
    }

    #[test]
    fn the_check_step_says_how_its_check_goes() {
        assert_eq!(check_text(None, Some((3, Some(10))), false, 0), "Checking\u{2026} 3 of 10");
        assert_eq!(check_text(None, Some((3, None)), false, 0), "Checking\u{2026}");
        assert_eq!(check_text(Some(true), None, false, 0), "It builds.");
        assert_eq!(check_text(Some(false), None, true, 2), "The check was stopped.");
        assert_eq!(check_text(Some(false), None, false, 1), "It doesn't build: 1 error. See Problems.");
        assert_eq!(check_text(Some(false), None, false, 4), "It doesn't build: 4 errors. See Problems.");
        assert_eq!(check_text(Some(false), None, false, 0), "It doesn't build. See Problems.");
    }

    #[test]
    fn a_conflicted_file_is_read_again_only_once_it_changed() {
        let root = std::env::temp_dir().join(format!("dove-conflicts-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let one = "<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\n";
        std::fs::write(root.join("a.txt"), one.repeat(2)).unwrap();
        assert_eq!(conflicts_in(&root, "a.txt"), 2);
        // Unchanged on disk: the count kept, the file not read (a read of
        // this one would find none).
        let modified = std::fs::metadata(root.join("a.txt")).unwrap().modified().unwrap();
        std::fs::write(root.join("a.txt"), "x".repeat(one.len() * 2)).unwrap();
        std::fs::File::options().write(true).open(root.join("a.txt")).unwrap().set_modified(modified).unwrap();
        assert_eq!(conflicts_in(&root, "a.txt"), 2);
        std::fs::write(root.join("a.txt"), one).unwrap();
        assert_eq!(conflicts_in(&root, "a.txt"), 1);
        assert_eq!(conflicts_in(&root, "gone.txt"), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_combined_answer_is_for_the_conflict_as_it_was() {
        let text = "a\n<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> main\nb\n<<<<<<< HEAD\np\n=======\nq\n>>>>>>> main\n";
        let (_, first) = first_conflict(text).unwrap();
        assert_eq!(first, "<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> main");
        // The first conflict resolved by hand since: the next one is not it.
        let resolved = resolve_conflict(text, 0, &["x"]).unwrap();
        assert_ne!(first_conflict(&resolved).map(|(_, conflict)| conflict), Some(first));
        assert!(first_conflict("no markers\n").is_none());
    }
}
