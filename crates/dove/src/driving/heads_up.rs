//! The heads-up (`design/agent-tools/computer-use-heads-up.png`): before an
//! agent first acts on a window, a card in the bottom-right corner says who
//! wants to use the computer, which window (Show flashes its outline), what
//! it will do (the agent's `plan`, else the op itself), and starts after a
//! three-second countdown unless the user says Not now.

use std::{sync::Arc, time::{Duration, Instant}};

use dove_agent::tools::computer::driving::{self, Answer, HeadsUp};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use super::{GlobalIndicator, Who, card, who};
use crate::{chrome::agent_stack::flock_tile, desktop_dock::ring::{Sweep, ring}, theme::tokens};

/// How long the card waits before the agent starts.
pub const COUNTDOWN: Duration = Duration::from_secs(3);

pub const WIDTH: f32 = 470.;
const PAD: f32 = 16.;
const HEADER: f32 = 40.;
const GAP: f32 = 14.;
const WINDOW_ROW: f32 = 46.;
const IT_WILL: f32 = 18.;
const ITEM: f32 = 24.;
const SAFETY: f32 = 20.;
const FOOTER: f32 = 64.;

/// The card's height for `items` steps.
pub fn height(items: usize) -> f32 {
    PAD + HEADER + GAP + WINDOW_ROW + GAP + IT_WILL + ITEM * items as f32 + 10. + SAFETY + 14. + 1. + FOOTER
}

/// What the card lists under "It will": the plan, else the op's own step.
pub fn items(heads_up: &HeadsUp) -> Vec<String> {
    if heads_up.plan.is_empty() { vec![heads_up.step.clone()] } else { heads_up.plan.clone() }
}

/// The keyboard glyph for steps that type or press keys, else the mouse.
fn item_icon(step: &str) -> IconName {
    let first = step.split_whitespace().next().unwrap_or_default().to_lowercase();
    match first.as_str() {
        "type" | "press" | "enter" | "paste" | "write" | "tab" => IconName::Keyboard,
        _ => IconName::Mouse,
    }
}

/// The countdown at `elapsed`: the whole seconds left to show (at least 1
/// while it runs) and the ring's share left.
pub fn countdown(elapsed: Duration) -> (u64, f32) {
    let left = COUNTDOWN.saturating_sub(elapsed);
    let seconds = left.as_millis().div_ceil(1000).max(1) as u64;
    (seconds, left.as_secs_f32() / COUNTDOWN.as_secs_f32())
}

/// The card.
pub struct HeadsUpCard {
    pub request: HeadsUp,
    icon: Option<Arc<Image>>,
    shown: Instant,
    who: Option<Who>,
    _countdown: Task<()>,
}

impl HeadsUpCard {
    pub fn new(request: HeadsUp, cx: &mut Context<Self>) -> Self {
        let icon = request.icon.as_ref().map(|png| Arc::new(Image::from_bytes(ImageFormat::Png, png.to_vec())));
        let id = request.id;
        // Each second redraws the number (the ring moves every frame,
        // unless motion is reduced); then the agent starts.
        let countdown = cx.spawn(async move |this, cx| {
            for _ in 0..COUNTDOWN.as_secs() {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
            driving::answer(id, Answer::Start);
        });
        Self { request, icon, shown: Instant::now(), who: None, _countdown: countdown }
    }
}

impl Render for HeadsUpCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if self.who.is_none() {
            self.who = who(&self.request.item_id, self.request.agent.as_deref(), cx);
        }
        let (name, task) = self
            .who
            .as_ref()
            .map_or_else(|| (SharedString::from("Flock"), SharedString::default()), |who| (who.name.clone(), who.task.clone()));
        let sub = if task.is_empty() { name.to_string() } else { format!("{name} · “{task}”") };
        let id = self.request.id;

        let header = h_flex()
            .h(px(HEADER))
            .gap(px(12.))
            .child(flock_tile(px(30.), px(8.), &t))
            .child(
                v_flex()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Flock wants to use your computer"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(t.text_muted)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(sub),
                    ),
            );

        let app_icon = match &self.icon {
            Some(icon) => img(icon.clone()).size(px(20.)).flex_none().into_any_element(),
            None => Icon::new(IconName::AppWindow).size(px(18.)).text_color(t.text_secondary).into_any_element(),
        };
        let window_row = h_flex()
            .h(px(WINDOW_ROW))
            .px(px(12.))
            .gap(px(10.))
            .rounded(px(10.))
            .bg(t.pill_bg)
            .border_1()
            .border_color(t.border)
            .child(app_icon)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(self.request.window.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(format!("{} · only this window", self.request.target.process)),
                    ),
            )
            .child(
                div()
                    .id("heads-up-show")
                    .flex_none()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.accent)
                    .cursor_pointer()
                    .hover(|style| style.opacity(0.8))
                    .child("Show")
                    .on_click(|_, _, cx| {
                        if let Some(indicator) = cx.try_global::<GlobalIndicator>().map(|global| global.0.clone()) {
                            indicator.update(cx, |indicator, cx| indicator.flash(cx));
                        }
                    }),
            );

        let steps = items(&self.request).into_iter().map(|step| {
            h_flex()
                .h(px(ITEM))
                .gap(px(10.))
                .child(Icon::new(item_icon(&step)).size(px(14.)).text_color(t.text_secondary))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.5))
                        .text_color(t.text)
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(step),
                )
        });
        let plan = v_flex()
            .child(div().h(px(IT_WILL)).text_size(px(12.)).text_color(t.text_muted).child("It will"))
            .children(steps)
            .child(
                h_flex()
                    .mt(px(10.))
                    .h(px(SAFETY))
                    .gap(px(8.))
                    .child(Icon::new(IconName::ShieldCheck).size(px(14.)).text_color(t.status_done))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(t.text_secondary)
                            .child("Never password fields. Esc or Stop ends it at once."),
                    ),
            );

        let elapsed = self.shown.elapsed();
        let (seconds, left) = countdown(elapsed);
        let reduced = cx.reduce_motion();
        if !reduced && elapsed < COUNTDOWN {
            window.request_animation_frame();
        }
        // Reduced motion: the ring steps with the number.
        let sweep = if reduced { seconds as f32 / COUNTDOWN.as_secs_f32() } else { left };
        let timer = h_flex()
            .gap(px(10.))
            .child(
                div()
                    .relative()
                    .size(px(32.))
                    .flex_none()
                    .child(ring(px(32.), Sweep::Fraction(sweep), t.text_secondary, t.border_strong))
                    .child(
                        h_flex()
                            .absolute()
                            .inset_0()
                            .justify_center()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(seconds.to_string()),
                    ),
            )
            .child(div().text_size(px(13.)).text_color(t.text_secondary).child(format!("Starts in {seconds} s")));
        let not_now = h_flex()
            .id("heads-up-not-now")
            .h(px(30.))
            .px(px(14.))
            .rounded(px(8.))
            .border_1()
            .border_color(t.border_strong)
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.text)
            .cursor_pointer()
            .hover(|style| style.bg(t.pill_bg))
            .child("Not now")
            .on_click(move |_, _, _| driving::answer(id, Answer::NotNow));
        let start_now = h_flex()
            .id("heads-up-start-now")
            .h(px(30.))
            .w(px(132.))
            .px(px(14.))
            .rounded(px(8.))
            .bg(t.primary)
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.on_primary)
            .cursor_pointer()
            .hover(|style| style.opacity(0.9))
            .justify_center()
            .gap(px(8.))
            .child("Start now")
            // Enter in dove's window starts it too (see `DrivingIndicator::init`).
            .child(div().text_size(px(12.)).opacity(0.75).child("↵"))
            .on_click(move |_, _, _| driving::answer(id, Answer::Start));

        card(&t)
            .size_full()
            .child(v_flex().p(px(PAD)).pb(px(14.)).gap(px(GAP)).child(header).child(window_row).child(plan))
            .child(div().h(px(1.)).bg(t.border))
            .child(
                h_flex()
                    .h(px(FOOTER))
                    .px(px(PAD))
                    .justify_between()
                    .child(timer)
                    .child(h_flex().gap(px(8.)).child(not_now).child(start_now)),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agent::tools::computer::driving::{Rect, Target};

    use super::*;

    fn request(plan: &[&str]) -> HeadsUp {
        HeadsUp {
            id: 1,
            item_id: "c".into(),
            agent: None,
            window: "Untitled - Notepad".into(),
            target: Target { id: 9, process: "notepad.exe".into(), bounds: Rect::default() },
            icon: None,
            step: "Click “Text Editor”".into(),
            plan: plan.iter().map(|step| (*step).to_owned()).collect(),
        }
    }

    #[test]
    fn it_lists_the_plan_else_the_op() {
        assert_eq!(items(&request(&[])), ["Click “Text Editor”"]);
        assert_eq!(items(&request(&["Click in the text area", "Type “Hi”"])), ["Click in the text area", "Type “Hi”"]);
        assert!(matches!(item_icon("Type “Hi”"), IconName::Keyboard));
        assert!(matches!(item_icon("Press Ctrl+S and save"), IconName::Keyboard));
        assert!(matches!(item_icon("Click in the text area"), IconName::Mouse));
    }

    #[test]
    fn the_countdown_counts_whole_seconds_down_to_one() {
        assert_eq!(countdown(Duration::ZERO), (3, 1.));
        assert_eq!(countdown(Duration::from_millis(1)).0, 3);
        assert_eq!(countdown(Duration::from_millis(1000)).0, 2);
        assert_eq!(countdown(Duration::from_millis(2500)), (1, 0.5 / 3.));
        assert_eq!(countdown(Duration::from_secs(5)), (1, 0.));
    }

    #[test]
    fn the_card_fits_its_steps() {
        assert_eq!(height(3), 329.);
        assert_eq!(height(1) + 2. * ITEM, height(3));
    }
}
