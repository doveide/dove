//! `Settings › Permissions` (macOS): one card with a row per permission
//! dove may use, each with its live status and its button. The rows turn
//! green when the user comes back from System Settings.

use std::time::Duration;

use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::{
    Permissions,
    view::{Layout, row},
};
use crate::{motion, theme::tokens};

const ROW_IN: Duration = Duration::from_millis(200);

pub struct PermissionsPage {
    /// Bumped each time the page is shown, to replay the entrance.
    generation: u64,
    _subscription: Option<Subscription>,
}

impl PermissionsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let _subscription = Permissions::global(cx).map(|permissions| cx.observe(&permissions, |_, _, cx| cx.notify()));
        Self { generation: 0, _subscription }
    }

    /// The page was opened: check again and replay the entrance.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        Permissions::refresh_global(cx);
        cx.notify();
    }
}

impl Render for PermissionsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let statuses = Permissions::global(cx).map(|permissions| permissions.read(cx).statuses().to_vec()).unwrap_or_default();
        let last = statuses.len().saturating_sub(1);
        let card = v_flex()
            .w_full()
            .rounded(t.radius_popover)
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.border_strong)
            .overflow_hidden()
            .children(
                statuses
                    .iter()
                    .enumerate()
                    .map(|(ix, (permission, status))| row(*permission, *status, Layout::Page, ix == last, &t)),
            );
        let delay = motion::stagger(0, cx);
        let total = (delay + motion::duration(ROW_IN, cx)).max(Duration::from_millis(1));
        div().relative().w_full().child(card).with_animation(
            ElementId::NamedInteger("permissions-card".into(), self.generation),
            Animation::new(total),
            move |card, t| {
                let t = motion::delayed(t, delay, total);
                let eased = 1. - (1. - t).powi(5);
                card.opacity(eased).top(px(4. * (1. - eased)))
            },
        )
    }
}
