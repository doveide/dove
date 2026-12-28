//! A commit or a pull request in the middle column: "‹ Your changes" back,
//! its summary (who, when, its files and lines, and what it does in a
//! sentence when AI was asked to explain it), its files, and the picked
//! file's diff.

use std::path::PathBuf;

use dove_git::log::CommitInfo;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ChangesPage, Mode, ai, diff::SectionKind, files::counts_label, model};
use crate::{
    changes::{ChangeSet, FileId, GitCompare},
    panes::file_icon,
    theme::{Tokens, tokens, with_alpha},
};

/// What is opened.
pub enum What {
    Commit { id: String, summary: String, author: String, email: String, time: i64 },
    PullRequest { number: u64, title: String },
}

/// AI's sentence about a commit.
pub enum Explained {
    Running,
    Done(SharedString),
    Failed(SharedString),
}

pub struct Opened {
    pub what: What,
    pub set: Entity<ChangeSet>,
    pub picked: Option<FileId>,
    pub explained: Option<Explained>,
    root: PathBuf,
}

impl Opened {
    pub fn commit(root: PathBuf, commit: &CommitInfo, cx: &mut Context<ChangesPage>) -> Self {
        let set = cx.new(|cx| ChangeSet::git(root.clone(), GitCompare::Commit(commit.id.clone()), cx));
        Self {
            what: What::Commit {
                id: commit.id.clone(),
                summary: commit.summary.clone(),
                author: commit.author.clone(),
                email: commit.email.clone(),
                time: commit.time,
            },
            set,
            picked: None,
            explained: None,
            root,
        }
    }

    pub fn pull_request(root: PathBuf, number: u64, title: String, base: String, head: String, cx: &mut Context<ChangesPage>) -> Self {
        let set = cx.new(|cx| ChangeSet::git(root.clone(), GitCompare::Revisions { old: base, new: head }, cx));
        Self { what: What::PullRequest { number, title }, set, picked: None, explained: None, root }
    }
}

impl ChangesPage {
    pub(super) fn render_opened(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Mode::Opened(opened) = &mut self.mode else { return div().into_any_element() };
        let set = opened.set.clone();
        let files = set.read(cx).files().to_vec();
        if opened.picked.is_none_or(|id| !files.iter().any(|file| file.id == id)) {
            opened.picked = files.first().map(|file| file.id);
        }
        let picked = opened.picked;
        let (title, short, meta_who, when) = match &opened.what {
            What::Commit { id, summary, author, email, time } => {
                let you =
                    self.snapshot.as_ref().and_then(|snapshot| snapshot.me.as_deref()).is_some_and(|me| me.eq_ignore_ascii_case(email));
                let when = super::gitkit::long_ago(Self::now_unix().saturating_sub(*time));
                (summary.clone(), id[..id.len().min(7)].to_string(), if you { "you".to_string() } else { author.clone() }, Some(when))
            }
            What::PullRequest { number, title } => (title.clone(), format!("#{number}"), String::new(), None),
        };
        let explained = match &opened.explained {
            Some(Explained::Running) => Some(("Explaining\u{2026}".into(), false)),
            Some(Explained::Done(text)) => Some((text.clone(), false)),
            Some(Explained::Failed(error)) => Some((error.clone(), true)),
            None => None,
        };
        let root = opened.root.clone();
        let counts = set.read(cx).counts();
        let path_of = |display: &str| root.join(display);
        let picked_display = picked.and_then(|id| files.iter().find(|file| file.id == id)).map(|file| file.display.to_string());
        let targets = picked.map(|id| vec![(SectionKind::View, set.clone(), id)]).unwrap_or_default();
        self.ensure_diff(targets, cx);
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(44.))
            .pl(px(10.))
            .pr(px(14.))
            .bg(t.chrome_bg)
            .border_b_1()
            .border_color(t.border_subtle)
            .child(back_button(
                "changes-back",
                "Your changes",
                &t,
                cx.listener(|this, _, _, cx| {
                    this.mode = Mode::Changes;
                    this.diff.reset();
                    cx.notify();
                }),
            ))
            .child(div().min_w_0().truncate().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
            .child(div().flex_1())
            .child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text_muted).child(short));
        let summary = div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .gap(px(8.))
            .pt(px(12.))
            .pb(px(10.))
            .px(px(16.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .when(!meta_who.is_empty(), |this| this.child(div().text_size(px(12.5)).text_color(t.text).child(meta_who)))
                    .when_some(when, |this, when| {
                        this.child(div().text_color(t.text_muted).child(when)).child(div().text_color(t.text_faint).child("·"))
                    })
                    .child(div().text_color(t.text_muted).child(model::files(files.len())))
                    .child(counts_label(counts.added, counts.removed, 12., &t)),
            )
            .when_some(explained, |this, (text, failed)| {
                this.child(
                    div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(8.))
                        .py(px(8.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .bg(with_alpha(t.purple, 0x12))
                        .child(div().pt(px(2.)).child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .line_height(px(18.))
                                .text_color(if failed { t.red } else { t.text_secondary })
                                .child(text),
                        ),
                )
            });
        let mut list = div().flex().flex_col().flex_none().gap(px(1.)).p(px(6.)).border_b_1().border_color(t.border_subtle);
        for file in &files {
            let selected = Some(file.id) == picked;
            let (name, folder) = model::name_and_folder(&file.display);
            let id = file.id;
            list = list.child(
                div()
                    .id(SharedString::from(format!("opened:{}", file.display)))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(with_alpha(t.blue, 0x24)))
                    .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Mode::Opened(opened) = &mut this.mode {
                            opened.picked = Some(id);
                        }
                        this.diff.reset();
                        cx.notify();
                    }))
                    .child(file_icon(&path_of(&file.display), t.text_secondary, &t).size(px(14.)))
                    .child(div().flex_none().text_size(px(12.5)).text_color(t.text).child(name))
                    .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(folder))
                    .child(div().flex_1())
                    .when_some(file.counts, |this, counts| this.child(counts_label(counts.added, counts.removed, 11.5, &t))),
            );
        }
        let body = match picked_display {
            Some(display) => self.render_body(&path_of(&display), false, window, cx),
            None => div().into_any_element(),
        };
        div().flex().flex_col().size_full().bg(t.panel_bg).child(header).child(summary).child(list).child(body).into_any_element()
    }

    /// Explain this commit: a sentence from AI over its diff.
    pub(super) fn explain_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Mode::Opened(opened) = &mut self.mode else { return };
        let What::Commit { id, summary, .. } = &opened.what else { return };
        let (id, summary, root) = (id.clone(), summary.clone(), opened.root.clone());
        opened.explained = Some(Explained::Running);
        let asked = id.clone();
        let job = cx.background_executor().spawn(async move {
            let diff = dove_git::sync::commit_patch(&root, &asked).map_err(|error| format!("{error:#}"))?;
            dove_agents::native::complete(ai::ROLE, ai::EXPLAIN_SYSTEM, &ai::explain_prompt(&summary, &diff))
                .map_err(|error| format!("{error:#}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = job.await;
            let _ = this.update(cx, |this, cx| {
                // Only into the commit it explains, if it is still open.
                if let Mode::Opened(opened) = &mut this.mode
                    && matches!(&opened.what, What::Commit { id: open, .. } if *open == id)
                {
                    opened.explained = Some(match answer {
                        Ok(text) => Explained::Done(text.into()),
                        Err(error) => Explained::Failed(error.into()),
                    });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

/// "‹ All changes", "‹ Your changes".
pub(super) fn back_button(
    id: &'static str,
    label: &'static str,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .h(px(23.))
        .pl(px(6.))
        .pr(px(8.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .on_click(move |event, window, cx| on_click(event, window, cx))
        .child(Icon::new(IconName::ChevronLeft).size(px(14.)).text_color(t.text))
        .child(div().text_size(px(12.)).text_color(t.text).child(label))
}
