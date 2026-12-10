//! "When Dove is in front" (sheet 169739): instead of a Windows
//! notification, a small banner in the window's top right corner: the
//! kind's tile, the title and what it is about, its first button and ×.
//! It goes away by itself; a click on it opens what it is about.

use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Btn, Control as _},
    theme::{tokens, with_alpha},
};

/// How long a banner stays.
const SHOWN_FOR: Duration = Duration::from_secs(6);

#[derive(Default)]
struct Banner {
    shown: Option<(u64, Instant)>,
    _hide: Option<Task<()>>,
}

impl Global for Banner {}

/// Show notification `id`'s banner (replacing one shown).
pub fn show(id: u64, cx: &mut App) {
    let hide = cx.spawn(async move |cx| {
        cx.background_executor().timer(SHOWN_FOR).await;
        cx.update(|cx| hide(id, cx));
    });
    let banner = cx.default_global::<Banner>();
    let replaced = banner.shown.map(|(shown, _)| shown).filter(|shown| *shown != id);
    banner.shown = Some((id, Instant::now()));
    banner._hide = Some(hide);
    if let Some(replaced) = replaced {
        super::forget(replaced, cx);
    }
    cx.refresh_windows();
}

/// Take notification `id`'s banner away, if it is the one shown, and with
/// it an entry kept only for the banner.
pub fn hide(id: u64, cx: &mut App) {
    let banner = cx.default_global::<Banner>();
    if banner.shown.is_some_and(|(shown, _)| shown == id) {
        banner.shown = None;
        super::forget(id, cx);
        cx.refresh_windows();
    }
}

/// Subtitle for the corner banner: prefixes the project name when the notice
/// belongs to a project so cross-project requests are immediately recognizable.
fn banner_sub(project: Option<&str>, note: Option<&str>, detail: &str) -> SharedString {
    let base = note.unwrap_or(detail);
    match project.filter(|project| !project.is_empty()) {
        Some(project) if base.is_empty() => SharedString::from(project.to_owned()),
        Some(project) if !base.starts_with(project) => SharedString::from(format!("{project} · {base}")),
        _ => SharedString::from(base.to_owned()),
    }
}

/// The banner, for the workspace to draw over everything (only in the
/// window in front).
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    if !window.is_window_active() {
        return None;
    }
    let (id, _) = cx.try_global::<Banner>()?.shown?;
    let entry = super::entry(id, cx)?;
    let t = tokens(cx);
    let kind = entry.notice.kind;
    let (icon, hue) = (kind.icon(), kind.hue(&t));
    // Spending's heads-up (sheet 156515): a lighter card ringed in yellow,
    // its wallet bare. A teammate's change to a shared flow (sheet 160509):
    // the same lighter card, plainly ringed, 560 wide, its branch bare.
    // The others (sheet 169739) the icon on a tile.
    let spending = kind == super::Kind::Spending;
    let shared = kind == super::Kind::SharedFlow;
    let bare = spending || shared;
    // Its one button: the main answer (Allow, a pause's Continue), else the
    // first that isn't Deny.
    let action = entry
        .notice
        .actions
        .iter()
        .position(|action| action.primary)
        .or_else(|| entry.notice.actions.iter().position(|action| action.label.as_ref() != "Deny"));
    let label = action.and_then(|ix| entry.notice.actions.get(ix)).map(|action| (action.label.clone(), action.primary));
    let sub = banner_sub(entry.notice.project.as_deref(), entry.notice.note.as_deref(), &entry.notice.detail);
    Some(
        div()
            .absolute()
            .top(crate::shell::top_bar::HEIGHT + px(12.))
            .right(px(16.))
            .child(
                div()
                    .id("notify-banner")
                    .control(accesskit::Role::Button, format!("{}, {sub}", entry.notice.title), &t)
                    .aria_live(accesskit::Live::Polite)
                    .occlude()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .pt(px(10.))
                    .pb(px(10.))
                    .pl(px(if bare { 14. } else { 12. }))
                    .pr(px(10.))
                    // The heads-up's note whole ("… ask you at $5.");
                    // longer titles end in "…".
                    .map(|this| if shared { this.w(px(560.)) } else { this.max_w(px(520.)) })
                    .bg(if bare && t.dark { t.tooltip_bg } else { t.raised_bg })
                    .border_1()
                    .border_color(if spending { with_alpha(t.yellow, 0x66) } else { t.veil(0x1f) })
                    .rounded(px(10.))
                    .shadow(vec![t.drop_shadow(10., 28., 0x90)])
                    .cursor_pointer()
                    .on_click(move |_, window, cx| {
                        // Open first: hiding drops an entry kept only for
                        // the banner.
                        super::open(id, window, cx);
                        hide(id, cx);
                    })
                    .child(if spending {
                        Icon::new(icon).size(px(15.)).text_color(hue).into_any_element()
                    } else if shared {
                        Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_secondary).into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(26.))
                            .rounded(px(7.))
                            .bg(with_alpha(hue, 0x29))
                            .child(Icon::new(icon).size(px(kind.icon_size())).text_color(hue))
                            .into_any_element()
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .min_w_0()
                            .when(shared, |this| this.flex_1())
                            // A request's title takes two lines: the command
                            // its Allow answers shows whole.
                            .child(
                                div()
                                    .map(|this| if kind == super::Kind::NeedsYou { this.line_clamp(2) } else { this.truncate() })
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(entry.notice.title.clone()),
                            )
                            .when(!sub.is_empty(), |this| {
                                this.child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(sub.clone()))
                            }),
                    )
                    .when_some(label.zip(action), |this, ((label, primary), ix)| {
                        let button = Btn::new("notify-banner-act", label).on_click(move |_, window, cx| {
                            super::act(id, ix, window, cx);
                            hide(id, cx);
                        });
                        this.child(if primary { button.primary() } else { button })
                    })
                    .child(
                        div()
                            .id("notify-banner-close")
                            .control(accesskit::Role::Button, "Dismiss", &t)
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(20.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .hover(|this| this.bg(t.veil(0x12)))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                hide(id, cx);
                            })
                            .child(Icon::new(IconName::X).size(px(13.)).text_color(t.text_muted)),
                    ),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::banner_sub;

    #[test]
    fn banner_subtitle_names_the_project_when_present() {
        assert_eq!(banner_sub(Some("tetris-wasm"), None, "build game").as_ref(), "tetris-wasm · build game");
        assert_eq!(banner_sub(Some("tetris-wasm"), None, "").as_ref(), "tetris-wasm");
        assert_eq!(banner_sub(None, None, "build game").as_ref(), "build game");
    }
}
