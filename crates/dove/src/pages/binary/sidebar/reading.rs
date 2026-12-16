//! A file still being read (state 2, "A big file, still being read"): under
//! the picker, the whole-file analysis' bar, "Decompiling N of M functions"
//! with the time left, and its stages; the function list below fills in,
//! each row saying whether its function is ready or waiting.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    binary::analysis::{Phase, Run},
    kit::spinner,
    panes::sidebar::parts::thousands,
    theme::Tokens,
};

/// The note under the list while the file is read.
pub(super) const FOOTNOTE: &str = "Finished functions open right away. Agents can start too.";

/// The time left, as the design says it ("about 8 s left").
pub(super) fn time_left(eta: Duration) -> String {
    let seconds = eta.as_secs().max(1);
    match seconds {
        0..60 => format!("about {seconds} s left"),
        60..3600 => format!("about {} min left", seconds.div_ceil(60)),
        _ => format!("about {} h left", seconds.div_ceil(3600)),
    }
}

/// The line over the stages ("Decompiling 21,412 of 34,063 functions").
pub(super) fn headline(run: &Run) -> String {
    match (&run.phase, run.counts) {
        (Phase::Waiting, _) => "Waiting for another file's analysis".to_owned(),
        (Phase::Running, Some(counts)) => {
            format!("Decompiling {} of {} functions", thousands(counts.done()), thousands(counts.candidates))
        }
        _ => "Finding functions".to_owned(),
    }
}

/// How far the bar is filled, 0 to 1.
pub(super) fn fraction(run: &Run) -> f32 {
    match run.counts {
        Some(counts) if counts.candidates > 0 => counts.done() as f32 / counts.candidates as f32,
        _ => 0.,
    }
}

/// One stage: a check when done, the blue spinner while it runs.
fn stage(done: bool, text: String, t: &Tokens) -> Div {
    h_flex()
        .gap(px(7.))
        .child(match done {
            true => Icon::new(IconName::CircleCheck).flex_none().size(px(10.)).text_color(t.green).into_any_element(),
            false => spinner(11., t.blue).into_any_element(),
        })
        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(if done { t.text_secondary } else { t.text }).child(text))
}

/// The progress under the picker while `run` is active.
pub(super) fn progress(run: &Run, t: &Tokens) -> Div {
    let found = run.counts.map(|counts| counts.candidates);
    let mut stages = vec![stage(true, "Read headers, sections and imports".to_owned(), t)];
    match found {
        Some(found) => {
            stages.push(stage(true, format!("Found {} functions", thousands(found)), t));
            let decompiling = match run.workers {
                Some(workers) if workers > 1 => format!("Decompiling, {workers} at a time"),
                _ => "Decompiling".to_owned(),
            };
            stages.push(stage(false, decompiling, t));
        }
        None => stages.push(stage(false, "Finding functions".to_owned(), t)),
    }
    v_flex()
        .flex_none()
        .w_full()
        .px(px(14.))
        .pt(px(8.))
        .pb(px(6.))
        .gap(px(8.))
        .child(
            div()
                .w_full()
                .h(px(6.))
                .rounded(px(3.))
                .bg(t.veil(0x14))
                .child(div().h_full().rounded(px(3.)).bg(t.blue).w(relative(fraction(run)))),
        )
        .child(
            // The sidebar is narrower than the design's cell: the count wraps
            // rather than losing its total.
            h_flex()
                .w_full()
                .items_start()
                .gap(px(6.))
                .child(
                    div()
                        .flex_shrink(1.)
                        .min_w_0()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .text_color(t.text_secondary)
                        .child(headline(run)),
                )
                .child(div().flex_1())
                .when_some(run.eta, |this, eta| {
                    this.child(div().flex_none().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(time_left(eta)))
                }),
        )
        .child(v_flex().w_full().py(px(4.)).gap(px(3.)).children(stages))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_time_left_reads_short() {
        assert_eq!(time_left(Duration::from_millis(7_400)), "about 7 s left");
        assert_eq!(time_left(Duration::ZERO), "about 1 s left");
        assert_eq!(time_left(Duration::from_secs(61)), "about 2 min left");
        assert_eq!(time_left(Duration::from_secs(7200)), "about 2 h left");
    }
}
