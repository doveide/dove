//! The toasts at the bottom right of the window: an agent in another
//! project finished or needs you (with Switch), and how a clone is coming
//! along.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use super::{ProjectShell, avatar, dashboard::progress_bar};
use crate::{
    chrome::agent_stack::agent_logo,
    motion,
    theme::{Tokens, tokens},
};

/// The toasts' place: in from the right, and above the flight bar (frame
/// 21023: 134px off the window's bottom with the bar 72px up).
const TOAST_RIGHT: f32 = 20.;
const TOAST_ABOVE_BAR: f32 = 62.;
const TOAST_WIDTH: f32 = 380.;

/// The toasts over the bottom right: agents in other projects, clones.
pub fn toasts(shell: &Entity<ProjectShell>, cx: &App) -> Option<AnyElement> {
    let this = shell.read(cx);
    // The first launch's status bar and an open clone dialog already show a
    // clone's progress.
    let shown_elsewhere = |job: &super::clone::CloneJob| {
        this.first_run.is_some() || matches!(&this.modal, Some((super::Modal::Clone(dialog), _)) if dialog.read(cx).job == Some(job.id))
    };
    let clones: Vec<_> = this.clones.iter().filter(|job| !shown_elsewhere(job)).map(super::clone::CloneJob::view).collect();
    if this.toasts.is_empty() && clones.is_empty() {
        return None;
    }
    let t = tokens(cx);
    let bar_top = t.dock_bar_bottom + t.dock_bar_height;
    let mut column = v_flex().gap(px(8.)).items_end();
    for job in clones {
        column = column.child(
            toast_card(&t)
                .child(
                    div()
                        .flex_none()
                        .size(px(30.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(9.))
                        .bg(t.raised_bg)
                        .child(Icon::new(IconName::Download).size(px(15.)).text_color(t.text_secondary)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(4.))
                        .child(toast_title(format!("Cloning {}", job.name), &t))
                        .child(progress_bar(job.progress, t.accent, 236., &t))
                        .child(toast_detail(format!("{} · {}%", job.phase, (job.progress * 100.).round() as u32), &t)),
                ),
        );
    }
    let weak = shell.downgrade();
    for (ix, toast) in this.toasts.iter().enumerate() {
        let status = this.statuses.iter().find(|status| dove_os::paths::same_path(&status.root, &toast.root));
        let logo = toast.session.upgrade().map(|session| session.read(cx).info().clone());
        let root = toast.root.clone();
        let switch = weak.clone();
        let mut tile = div().relative().flex_none().size(px(30.));
        if let Some(status) = status {
            tile = tile.child(avatar::tile(status, 30., &t));
        }
        if let Some(info) = logo {
            tile = tile.child(
                div()
                    .absolute()
                    .left(px(16.))
                    .top(px(16.))
                    .rounded_full()
                    .border_2()
                    .border_color(t.panel_bg)
                    .child(agent_logo(&info, px(16.), &t)),
            );
        }
        column = column.child(
            toast_card(&t)
                .id(("dove-project-toast", ix))
                .child(tile)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(toast_title(toast.title.to_string(), &t))
                        .child(toast_detail(toast.detail.to_string(), &t)),
                )
                .child(
                    avatar::button(("dove-project-toast-switch", ix), "Switch", t.panel_bg, t.text, Some(t.border_strong), false, &t)
                        .on_click(move |_, window, cx| {
                            let root = root.clone();
                            let _ = switch.update(cx, |shell, cx| {
                                if let Some(ix) = shell.set.position(&root) {
                                    shell.activate(ix, window, cx);
                                } else {
                                    shell.open(root, window, cx);
                                }
                            });
                        }),
                )
                .with_spring(
                    ("dove-project-toast-in", toast.born.elapsed().as_nanos() as u64 ^ toast.session.entity_id().as_u64()),
                    SpringAnimation::new(motion::spring_pop()).to(1f32).from(0f32),
                    |card, shown| card.left(px(24.) * (1. - shown)).opacity(shown.clamp(0., 1.)),
                ),
        );
    }
    Some(
        div()
            .absolute()
            .right(px(TOAST_RIGHT))
            .bottom(bar_top + px(TOAST_ABOVE_BAR))
            .child(column)
            .into_any_element(),
    )
}

fn toast_card(t: &Tokens) -> Div {
    h_flex()
        .relative()
        .w(px(TOAST_WIDTH))
        .gap(px(10.))
        .px(px(14.))
        .py(px(12.))
        .rounded(px(14.))
        .backdrop_blur(t.popover_blur)
        .bg(t.popover_bg)
        .border_1()
        .border_color(t.glass_border)
        .shadow(vec![t.popover_shadow.clone()])
        .font_family(t.ui_font.clone())
        .occlude()
}

fn toast_title(text: String, t: &Tokens) -> Div {
    div()
        .truncate()
        .text_size(px(13.))
        .line_height(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text)
        .child(text)
}

fn toast_detail(text: String, t: &Tokens) -> Div {
    div()
        .truncate()
        .text_size(px(11.5))
        .line_height(px(14.))
        .text_color(t.text_muted)
        .child(text)
}
