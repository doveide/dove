//! The join overlay: a card under the top strip to paste a teammate's Live
//! Share link into. Enter joins, Esc (or a click outside) closes it. A link
//! already on the clipboard is filled in.

use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Enter, Escape, Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    motion,
    theme::{Tokens, tokens},
};

const WIDTH: Pixels = px(460.);
/// The card's distance from the window's right edge and the strip's bottom.
const RIGHT_INSET: Pixels = px(20.);
const TOP_GAP: Pixels = px(4.);

/// The overlay is done: the link to join, or `None` when it was closed.
pub(crate) struct Done(pub Option<String>);

pub(crate) struct JoinOverlay {
    input: Entity<InputState>,
    /// What's wrong with what was pasted, after Enter.
    error: Option<SharedString>,
    opened: Instant,
    _subscription: Subscription,
}

impl EventEmitter<Done> for JoinOverlay {}

impl JoinOverlay {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pasted = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|text| dove_share::parse_link(text).is_some())
            .map(|text| text.trim().to_owned());
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("dove://join/…");
            if let Some(link) = &pasted {
                input.set_value(link.clone(), window, cx);
            }
            input
        });
        let subscription = cx.subscribe(&input, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && this.error.take().is_some() {
                cx.notify();
            }
        });
        Self { input, error: None, opened: Instant::now(), _subscription: subscription }
    }

    pub(crate) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn confirm(&mut self, _: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let text = self.input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if dove_share::parse_link(&text).is_some() {
            cx.emit(Done(Some(text)));
        } else {
            self.error = Some("That isn't a Live Share link: paste the dove://join/… link your teammate sent.".into());
            cx.notify();
        }
    }

    fn dismiss(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        cx.emit(Done(None));
    }
}

/// A key chip.
fn kbd(label: &'static str, t: &Tokens) -> Div {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(5.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_strong)
        .font_family(t.mono_font.clone())
        .text_size(px(10.5))
        .line_height(px(14.))
        .text_color(t.text_secondary)
        .child(label)
}

impl Render for JoinOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let field = h_flex()
            .w_full()
            .h(px(34.))
            .px(px(10.))
            .gap(px(8.))
            .flex_none()
            .rounded(px(9.))
            .bg(t.raised_bg)
            .when(self.error.is_some(), |field| field.border_1().border_color(t.danger.opacity(0.6)))
            .child(Icon::new(IconName::Link).size(px(14.)).text_color(t.text_muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.input).appearance(false).px_0().py_0().text_size(px(12.5))),
            );
        let footer = h_flex()
            .w_full()
            .flex_none()
            .gap(px(6.))
            .pt(px(2.))
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .child(div().flex_1().min_w_0().child("The host lets you in; your key shows in their prompt."))
            .child(kbd("Enter", &t))
            .child("join")
            .child(kbd("Esc", &t))
            .child("close");
        let viewport = window.viewport_size();
        let card = v_flex()
            .id("live-share-join")
            .w(WIDTH)
            .p(px(12.))
            .gap(px(8.))
            .rounded(px(14.))
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .occlude()
            .capture_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(Self::dismiss))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                // The press that opened it lands outside too.
                if this.opened.elapsed() > Duration::from_millis(150) {
                    cx.emit(Done(None));
                }
            }))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(Icon::new(IconName::Users).size(px(15.)).text_color(t.accent))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Join Live Share"),
                    ),
            )
            .child(
                div()
                    .text_size(t.row_size)
                    .text_color(t.text_secondary)
                    .child("Paste the link a teammate sent you. Open the same repository first: you share your work in it."),
            )
            .child(field)
            .when_some(self.error.clone(), |card, error| {
                card.child(div().text_size(px(11.5)).text_color(t.danger).child(error))
            })
            .child(footer)
            .with_spring(
                "live-share-join-in",
                SpringAnimation::new(motion::spring_pop()).to(1f32).from(0f32),
                |card, p| card.opacity(p.clamp(0., 1.)).top(px((1. - p) * -8.)),
            );

        deferred(
            anchored()
                .anchor(Anchor::TopRight)
                .position(point(viewport.width - RIGHT_INSET, t.top_strip_height + TOP_GAP))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(1)
    }
}
