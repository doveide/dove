//! The card a binary's documents show when its file changed on disk (state
//! 08): "notepad.exe changed since Dove read it", how many functions still
//! match, Read the new version and Keep the old one. It sits in each
//! document's contextual bar, over the document's body.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    binary::{
        changed::{Changed, Found, State},
        session::{BinaryKey, BinarySession},
    },
    pages::binary::ContextBar,
    theme::{tokens, with_alpha},
};

/// Put the card on every document of a binary whose file changed, and
/// take it off the others (a bar another view holds stays).
pub fn sync(session: &Entity<BinarySession>, cx: &mut App) {
    let Some(changed) = Changed::get(session, cx) else {
        return;
    };
    for panel in crate::pages::binary::documents(session, cx) {
        let id = panel.read(cx).id(cx);
        let shows = id.kind != super::KIND.name
            && matches!(
                changed.read(cx).state(id.binary),
                Some(State::Found(_) | State::Reading(_) | State::Failed { found: Some(_), .. })
            );
        let ours = panel.read(cx).bar().map(|bar| bar.view.clone().downcast::<ChangedCard>().is_ok());
        match (shows, ours) {
            (true, None) => {
                let card = cx.new(|cx| ChangedCard::new(session.clone(), changed.clone(), id.binary, cx));
                panel.update(cx, |panel, cx| panel.set_bar(Some(ContextBar { view: card.into(), replaces_breadcrumb: false }), cx));
            }
            (false, Some(true)) => panel.update(cx, |panel, cx| panel.set_bar(None, cx)),
            _ => {}
        }
    }
}

pub struct ChangedCard {
    session: Entity<BinarySession>,
    changed: Entity<Changed>,
    key: BinaryKey,
    _subscription: Subscription,
}

impl ChangedCard {
    fn new(session: Entity<BinarySession>, changed: Entity<Changed>, key: BinaryKey, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&changed, |_, _, cx| cx.notify());
        Self { session, changed, key, _subscription: subscription }
    }
}

impl Render for ChangedCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let name = self.session.read(cx).get(self.key).map(|binary| binary.name.clone()).unwrap_or_default();
        let (found, reading, failed): (Option<Found>, bool, Option<SharedString>) = match self.changed.read(cx).state(self.key) {
            Some(State::Found(found)) => (Some(found.clone()), false, None),
            Some(State::Reading(found)) => (Some(found.clone()), true, None),
            Some(State::Failed { found, message }) => (found.clone(), false, Some(message.clone())),
            _ => (None, false, None),
        };
        let Some(found) = found else {
            return div().into_any_element();
        };
        let key = self.key;
        let (read, keep) = (self.changed.clone(), self.changed.clone());
        let button = |id: &'static str, label: &'static str, primary: bool| {
            h_flex()
                .id(id)
                .flex_none()
                .gap(px(6.))
                .px(px(9.))
                .py(px(3.))
                .rounded(px(6.))
                .text_size(px(12.))
                .line_height(px(15.))
                .when(primary, |this| this.bg(t.text).text_color(t.chrome_bg).font_weight(FontWeight::SEMIBOLD))
                .when(!primary, |this| this.border_1().border_color(t.veil(0x24)).text_color(t.text).font_weight(FontWeight::MEDIUM))
                .when(reading, |this| this.opacity(0.5))
                .when(!reading, |this| this.cursor_pointer())
                .child(label)
        };
        let banner = v_flex()
            .w_full()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(9.))
            .bg(with_alpha(t.blue, 0x14))
            .border_1()
            .border_color(with_alpha(t.blue, 0x59))
            .child(
                h_flex().w_full().gap(px(8.)).child(Icon::new(IconName::RefreshCw).flex_none().size(px(15.)).text_color(t.blue)).child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(format!("{name} changed since Dove read it")),
                ),
            )
            .child(div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.text_secondary).child(found.sentence()))
            .children(failed.map(|message| div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.error_text).child(message)))
            .child(
                h_flex()
                    .gap(px(8.))
                    .pt(px(2.))
                    .child(
                        button("binary-changed-read", "Read the new version", true)
                            .when(!reading, |this| this.on_click(move |_, _, cx| read.update(cx, |changed, cx| changed.read_new(key, cx)))),
                    )
                    .child(
                        button("binary-changed-keep", "Keep the old one", false)
                            .when(!reading, |this| this.on_click(move |_, _, cx| keep.update(cx, |changed, cx| changed.keep_old(key, cx)))),
                    ),
            );
        v_flex()
            .id("binary-changed-card")
            .flex_none()
            .w_full()
            .max_w(px(480.))
            .gap(px(10.))
            .p(px(16.))
            .font_family(t.ui_font.clone())
            .child(banner)
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(14.))
                    .text_color(t.text_muted)
                    .child("The old version stays readable until you close it."),
            )
            .into_any_element()
    }
}
