//! The Flock card of a review run (`design/app/pr-3-flock.png`, left):
//! "Flock on <branch> · k of n done", a row per review thread (its worker,
//! who said what where, then the commit pushed for it or what the worker
//! is doing, and a pushed / working pill), the note that threads resolve
//! only after the user looks with "Review pushed fixes", and under the card
//! each reply posted on GitHub.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AgentPanel, cards, flock::humanize_activity};
use crate::{
    github,
    pr_flock::{
        jobs::{FileStat, Job, JobState},
        run::ReviewRun,
    },
    theme::Tokens,
};

/// The avatars' size.
const AVATAR: f32 = 22.;

/// What a row's mono line says: the commit (pushed), the work (working),
/// or why it failed.
fn detail(job: &Job, edited: Option<&str>, activity: Option<&str>) -> (String, Option<String>) {
    match &job.state {
        JobState::Pushed { sha, files, reply } => {
            let short = &sha[..sha.len().min(7)];
            let files = files_label(files);
            match reply {
                Ok(_) => (format!("{short} \u{b7} {files} \u{b7} replied on GitHub"), None),
                Err(err) => (format!("{short} \u{b7} {files}"), Some(format!("reply failed: {err}"))),
            }
        }
        JobState::Working => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(file) = edited {
                parts.push(format!("editing {file}"));
            }
            if let Some(activity) = activity.map(humanize_activity).filter(|activity| !activity.starts_with("editing")) {
                parts.push(activity);
            }
            if parts.is_empty() {
                parts.push("reading the thread".into());
            }
            (parts.join(" \u{b7} "), None)
        }
        JobState::Finishing => ("committing, pushing, replying".into(), None),
        JobState::Queued => ("waiting for its worker".into(), None),
        JobState::Failed(reason) => (String::new(), Some(reason.clone())),
    }
}

/// `gutter.rs +4 -2`, `gutter.rs +4 -2, 2 more`.
fn files_label(files: &[FileStat]) -> String {
    let Some(first) = files.first() else { return "no files".into() };
    let name = first.path.rsplit('/').next().unwrap_or(&first.path);
    let mut label = format!("{name} +{} -{}", first.added, first.removed);
    if files.len() > 1 {
        label.push_str(&format!(", {} more", files.len() - 1));
    }
    label
}

/// A round avatar with `name`'s initial on `color`.
fn avatar(name: &str, color: Hsla, t: &Tokens) -> Div {
    div()
        .flex_none()
        .size(px(AVATAR))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(color)
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.on_primary)
        .child(crate::user::first_letter(name))
}

/// A row's pill: ✓ pushed, ◯ working, queued, ✕ failed.
fn pill(state: &JobState, t: &Tokens) -> Div {
    let (label, color) = match state {
        JobState::Pushed { .. } => ("pushed", t.status_done),
        JobState::Working | JobState::Finishing => ("working", t.accent),
        JobState::Queued => ("queued", t.text_muted),
        JobState::Failed(_) => ("failed", t.danger),
    };
    let mark = match state {
        JobState::Pushed { .. } => Some(Icon::new(IconName::Check).size(px(11.)).text_color(color).into_any_element()),
        JobState::Failed(_) => Some(Icon::new(IconName::X).size(px(11.)).text_color(color).into_any_element()),
        JobState::Working | JobState::Finishing => {
            Some(div().flex_none().size(px(9.)).rounded_full().border(px(1.5)).border_color(color).into_any_element())
        }
        JobState::Queued => None,
    };
    h_flex()
        .flex_none()
        .gap(px(5.))
        .px(px(8.))
        .h(px(20.))
        .rounded(px(10.))
        .bg(color.opacity(0.14))
        .children(mark)
        .child(div().whitespace_nowrap().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(color).child(label))
}

impl AgentPanel {
    /// The review run's card and the replies it posted.
    pub(super) fn render_review(&mut self, run: Entity<ReviewRun>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(session) = self.session.clone() else {
            return div().into_any_element();
        };
        let session = session.read(cx);
        let run_ref = run.read(cx);
        let (number, branch, login) = (run_ref.pr.number, run_ref.branch().to_owned(), run_ref.login.clone());
        let total = run_ref.jobs.len();
        let done = run_ref.done();
        let any_pushed = !run_ref.pushed.is_empty();

        let rows: Vec<AnyElement> = run_ref
            .jobs
            .iter()
            .enumerate()
            .map(|(ix, job)| {
                let agent = session.subagents().iter().find(|agent| agent.name == job.worker);
                let edited = session
                    .worker_edits()
                    .iter()
                    .rev()
                    .find(|edit| *edit.agent == *job.worker)
                    .and_then(|edit| edit.call.locations.last())
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned());
                let (line, problem) = detail(job, edited.as_deref(), agent.and_then(|agent| agent.activity.as_deref()));
                let pushed = matches!(job.state, JobState::Pushed { .. });
                let name: Arc<str> = job.worker.as_str().into();
                let hover = t.hover_bg;
                h_flex()
                    .id(("review-job", ix))
                    .w_full()
                    .items_start()
                    .gap(px(10.))
                    .px(px(14.))
                    .py(px(10.))
                    .when(ix > 0, |this| this.border_t_1().border_color(t.border))
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover))
                    .child(crate::chrome::agent_stack::flock_logo(px(AVATAR), t))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(SharedString::from(job.worker.clone())))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(t.text_muted)
                                    .child(SharedString::from(format!("{} on {}: {}", job.author(), job.place(), job.quote()))),
                            )
                            .when(!line.is_empty(), |this| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(t.mono_font.clone())
                                        .text_size(px(11.5))
                                        .text_color(if pushed { t.git_added } else { t.text_secondary })
                                        .child(SharedString::from(line)),
                                )
                            })
                            .when_some(problem, |this, problem| {
                                this.child(div().text_size(px(11.5)).font_family(t.mono_font.clone()).text_color(t.danger).child(SharedString::from(problem)))
                            }),
                    )
                    .child(pill(&job.state, t))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_watch_on(Some(name.clone()), window, cx)))
                    .into_any_element()
            })
            .collect();

        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .px(px(14.))
            .py(px(9.))
            .border_b_1()
            .border_color(t.border)
            .child(Icon::new(IconName::Sparkle).size(px(13.)).text_color(t.accent))
            .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Flock"))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(format!("on {branch} \u{b7} {done} of {total} done"))),
            )
            .child(div().flex_1())
            .child(self.watch_link("review-watch", t, cx));

        let (border, hover) = (t.border_strong, t.hover_bg);
        let review = h_flex()
            .id("review-pushed-fixes")
            .flex_none()
            .h(px(28.))
            .px(px(12.))
            .rounded(px(7.))
            .border_1()
            .border_color(border)
            .text_size(px(12.5))
            .text_color(if any_pushed { t.text } else { t.text_muted })
            .child("Review pushed fixes")
            .when(any_pushed, |this| {
                this.cursor_pointer().hover(move |this| this.bg(hover)).on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                    window.dispatch_action(Box::new(github::OpenPullRequest { number, review: false }), cx);
                }))
            });
        let footer = v_flex()
            .w_full()
            .gap(px(10.))
            .px(px(14.))
            .pt(px(10.))
            .pb(px(12.))
            .border_t_1()
            .border_color(t.border)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(format!(
                        "Pushes go to {branch}. Threads resolve only after you look: each reply says what changed and links the commit."
                    ))),
            )
            .child(h_flex().child(review));

        let card = cards::card(t).child(header).child(v_flex().w_full().children(rows)).child(footer);

        let replies: Vec<AnyElement> = run_ref
            .pushed
            .iter()
            .filter_map(|&ix| {
                let job = run_ref.jobs.get(ix)?;
                let JobState::Pushed { reply: Ok(body), .. } = &job.state else { return None };
                Some(
                    v_flex()
                        .w_full()
                        .gap(px(8.))
                        .px(px(14.))
                        .py(px(12.))
                        .rounded(px(12.))
                        .bg(t.window_bg)
                        .border_1()
                        .border_color(t.border)
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .text_color(t.text_muted)
                                .child(Icon::new(IconName::Github).size(px(13.)))
                                .child(div().text_size(px(12.)).child(SharedString::from(format!("Posted on GitHub, under {}'s thread", job.author())))),
                        )
                        .child(
                            h_flex()
                                .items_start()
                                .gap(px(10.))
                                // The reply is posted as the signed-in GitHub user.
                                .child(avatar(&login, t.accent, t))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.))
                                        .child(
                                            h_flex()
                                                .gap(px(6.))
                                                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(SharedString::from(login.clone())))
                                                .child(div().text_size(px(12.)).text_color(t.text_muted).child("via dove")),
                                        )
                                        .child(div().text_size(px(13.5)).line_height(px(21.)).text_color(t.text).child(SharedString::from(body.clone()))),
                                ),
                        )
                        .into_any_element(),
                )
            })
            .collect();

        v_flex().w_full().gap(px(12.)).child(card).children(replies).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::{Comment, Side, Thread};
    use chrono::Utc;
    use core::prelude::v1::test;

    fn job(state: JobState) -> Job {
        Job {
            number: 1,
            worker: "Server".into(),
            thread: Thread {
                id: "T1".into(),
                path: "src/gutter.rs".into(),
                line: Some(38),
                original_line: Some(38),
                side: Side::Right,
                resolved: false,
                outdated: false,
                comments: vec![Comment { id: "c".into(), author: "jonas".into(), body: "Read the setting once.".into(), created: Utc::now() }],
            },
            state,
        }
    }

    #[test]
    fn rows_say_the_commit_or_the_work() {
        let files = vec![FileStat { path: "src/gutter.rs".into(), added: 4, removed: 2 }];
        let pushed = job(JobState::Pushed { sha: "a91c2f4e0b".into(), files: files.clone(), reply: Ok("x".into()) });
        assert_eq!(detail(&pushed, None, None), ("a91c2f4 \u{b7} gutter.rs +4 -2 \u{b7} replied on GitHub".into(), None));
        let unanswered = job(JobState::Pushed { sha: "a91c2f4e0b".into(), files, reply: Err("HTTP 502".into()) });
        assert_eq!(detail(&unanswered, None, None), ("a91c2f4 \u{b7} gutter.rs +4 -2".into(), Some("reply failed: HTTP 502".into())));
        let working = job(JobState::Working);
        assert_eq!(
            detail(&working, Some("settings.rs"), Some("$ cargo test -p dove-git")),
            ("editing settings.rs \u{b7} running cargo test -p dove-git".into(), None)
        );
        assert_eq!(detail(&job(JobState::Failed("Push rejected".into())), None, None), (String::new(), Some("Push rejected".into())));
    }
}
