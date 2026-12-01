//! What the live view shows of a browser session, from its events alone:
//! the caption (what it does, step n of m, the last value read), the
//! progress dots, the tallies, and the element outlined (held a moment
//! after its op ends).

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use dove_agent::tools::browser::live::{LiveEvent, LiveTarget, Nearby, Tally};

/// How long the outline, cursor and ripple stay after their op ended.
pub const HOLD: Duration = Duration::from_millis(600);
/// The progress dots shown at most (the latest ops).
pub const MAX_DOTS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
struct Step {
    call_id: String,
    caption: String,
    action: bool,
    burst: u64,
    index: usize,
    state: StepState,
}

/// The element an op acts on, as shown over the page.
#[derive(Clone, Debug, PartialEq)]
pub struct Aim {
    pub call_id: String,
    pub target: LiveTarget,
    /// Unique per aim: keys the ripple's animation.
    pub seq: u64,
    /// When its op ended.
    pub ended: Option<Instant>,
}

/// One progress dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    Done,
    Failed,
    Running,
    /// Called, waiting its turn.
    Queued,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caption {
    /// `Clicking “Bump”`.
    pub text: String,
    /// `step 2 of 2 · after: Clicks: 2`.
    pub detail: Option<String>,
}

#[derive(Debug, Default)]
pub struct LiveModel {
    pub url: String,
    pub taken_over: bool,
    pub tally: Tally,
    /// The viewport of the latest frame, CSS px.
    pub viewport: (f64, f64),
    steps: Vec<Step>,
    /// Calls per burst so far.
    bursts: HashMap<u64, usize>,
    /// The latest read value, and how many steps had started then.
    read: Option<(usize, String)>,
    aim: Option<Aim>,
    aims: u64,
    calls: HashSet<String>,
}

impl LiveModel {
    /// Take in an event (frames are the view's); whether anything shown
    /// changed.
    pub fn apply(&mut self, event: LiveEvent, now: Instant) -> bool {
        match event {
            LiveEvent::Frame { viewport, .. } => {
                let changed = self.viewport != viewport;
                self.viewport = viewport;
                changed
            }
            LiveEvent::Url(url) => {
                let changed = self.url != url;
                self.url = url;
                changed
            }
            LiveEvent::Queued { burst, ops } => {
                let size = self.bursts.entry(burst).or_default();
                let changed = *size < ops;
                *size = (*size).max(ops);
                changed
            }
            LiveEvent::Step(step) => {
                self.calls.insert(step.call_id.clone());
                let size = self.bursts.entry(step.burst).or_default();
                *size = (*size).max(step.index);
                self.steps.push(Step {
                    call_id: step.call_id,
                    caption: step.caption,
                    action: step.action,
                    burst: step.burst,
                    index: step.index,
                    state: StepState::Running,
                });
                true
            }
            LiveEvent::Aim { call_id, caption, target } => {
                if let Some(step) = self.steps.iter_mut().rev().find(|step| step.call_id == call_id) {
                    step.caption = caption;
                }
                self.aims += 1;
                self.aim = Some(Aim { call_id, target, seq: self.aims, ended: None });
                true
            }
            LiveEvent::Done { call_id, ok, read } => {
                if let Some(step) = self.steps.iter_mut().rev().find(|step| step.call_id == call_id) {
                    step.state = if ok { StepState::Done } else { StepState::Failed };
                }
                if let Some(read) = read {
                    self.read = Some((self.steps.len(), read));
                }
                if let Some(aim) = self.aim.as_mut().filter(|aim| aim.call_id == call_id) {
                    aim.ended = Some(now);
                }
                true
            }
            LiveEvent::Tally(tally) => {
                let changed = self.tally != tally;
                self.tally = tally;
                changed
            }
            LiveEvent::TakenOver(taken) => {
                let changed = self.taken_over != taken;
                self.taken_over = taken;
                changed
            }
        }
    }

    /// Whether `call_id` is one of this session's ops.
    pub fn has_call(&self, call_id: &str) -> bool {
        self.calls.contains(call_id)
    }

    pub fn running(&self) -> bool {
        self.steps.iter().any(|step| step.state == StepState::Running)
    }

    /// The step the caption is about: the one running, else the latest
    /// action (a read after it shows as its result), else the latest.
    fn shown(&self) -> Option<(usize, &Step)> {
        let steps = self.steps.iter().enumerate();
        steps
            .clone()
            .rev()
            .find(|(_, step)| step.state == StepState::Running)
            .or_else(|| steps.clone().rev().find(|(_, step)| step.action))
            .or_else(|| self.steps.iter().enumerate().next_back())
    }

    pub fn caption(&self) -> Option<Caption> {
        let (ix, step) = self.shown()?;
        let mut detail = Vec::new();
        let size = self.bursts.get(&step.burst).copied().unwrap_or(step.index);
        if size > 1 {
            detail.push(format!("step {} of {size}", step.index));
        }
        if let Some((after, value)) = &self.read
            && *after > ix
        {
            detail.push(format!("after: {value}"));
        }
        if step.state == StepState::Failed {
            detail.push("failed".into());
        }
        Some(Caption { text: step.caption.clone(), detail: (!detail.is_empty()).then(|| detail.join(" · ")) })
    }

    /// The latest ops as dots, then the calls still waiting their turn.
    pub fn dots(&self) -> Vec<Dot> {
        let mut dots: Vec<Dot> = self
            .steps
            .iter()
            .map(|step| match step.state {
                StepState::Running => Dot::Running,
                StepState::Done => Dot::Done,
                StepState::Failed => Dot::Failed,
            })
            .collect();
        if let Some(last) = self.steps.last() {
            let started = self.steps.iter().filter(|step| step.burst == last.burst).count();
            let size = self.bursts.get(&last.burst).copied().unwrap_or(started);
            dots.extend(std::iter::repeat_n(Dot::Queued, size.saturating_sub(started)));
        }
        let skip = dots.len().saturating_sub(MAX_DOTS);
        dots.split_off(skip)
    }

    /// The element shown now: its op runs, or ended less than [`HOLD`] ago.
    pub fn aim(&self, now: Instant) -> Option<&Aim> {
        self.aim.as_ref().filter(|aim| aim.ended.is_none_or(|ended| now.duration_since(ended) < HOLD))
    }

    /// When the outline shown now goes.
    pub fn aim_ends(&self) -> Option<Instant> {
        self.aim.as_ref()?.ended.map(|ended| ended + HOLD)
    }
}

/// `console 0 errors`, `network 2 requests, 0 failed`.
pub fn tally_line(tally: Tally) -> (String, String) {
    let plural = |count: usize, one: &str, many: &str| format!("{count} {}", if count == 1 { one } else { many });
    (
        format!("console {}", plural(tally.errors, "error", "errors")),
        format!("network {}, {} failed", plural(tally.requests, "request", "requests"), tally.failed),
    )
}

/// Where a frame of a `viewport` (CSS px) shows in a page area of
/// `area` (logical px): fitted whole, centred. Its origin and scale.
pub fn fit(viewport: (f64, f64), area: (f32, f32)) -> ((f32, f32), f32) {
    let (vw, vh) = (viewport.0.max(1.) as f32, viewport.1.max(1.) as f32);
    let scale = (area.0 / vw).min(area.1 / vh);
    (((area.0 - vw * scale) / 2., (area.1 - vh * scale) / 2.), scale)
}

/// The ref tag over the page: its height and its gap to the outline.
pub const TAG_HEIGHT: f32 = 20.;
pub const TAG_GAP: f32 = 5.;

/// Where the ref tag goes (its top, page px) for an outline at `top` that is
/// `height` tall: above it or below it, whichever stays in the page and
/// covers less of it (`cover` of a tag at that top, compared in order);
/// above when even. Over an outline that fills the page, just inside its
/// top.
pub fn tag_top<C: PartialOrd>(top: f32, height: f32, page_height: f32, cover: impl Fn(f32) -> C) -> f32 {
    let above = top - TAG_GAP - TAG_HEIGHT;
    let below = top + height + TAG_GAP;
    match (above >= 0., below + TAG_HEIGHT <= page_height) {
        (true, true) if cover(below) < cover(above) => below,
        (true, _) => above,
        (false, true) => below,
        (false, false) => top.max(0.) + TAG_GAP,
    }
}

/// How much of the page a tag at `rect` covers, by the boxes of what shows
/// near the element (`nearby`, viewport CSS px; `place` maps a point of
/// them to page px): the area of text it covers, then of controls. Text
/// counts first, so a tag rather lies over a button's fill than over a
/// line of text.
pub fn covered(nearby: &Nearby, place: impl Fn(f64, f64) -> (f32, f32), rect: [f32; 4]) -> (f32, f32) {
    let area = |boxes: &[[f64; 4]]| -> f32 {
        boxes
            .iter()
            .map(|&[x, y, width, height]| {
                let (left, top) = place(x, y);
                let (right, bottom) = place(x + width, y + height);
                let overlap_x = (right.min(rect[0] + rect[2]) - left.max(rect[0])).max(0.);
                let overlap_y = (bottom.min(rect[1] + rect[3]) - top.max(rect[1])).max(0.);
                overlap_x * overlap_y
            })
            .sum()
    };
    (area(&nearby.text), area(&nearby.controls))
}

/// How much is drawn in `rect` (x, y, width, height in frame px) of a
/// BGRA frame `width` px wide: the pixels, every other one sampled, unlike
/// its first. 0 on a blank background.
pub fn ink(pixels: &[u8], width: usize, rect: [f32; 4]) -> usize {
    let height = pixels.len() / (width * 4).max(1);
    let clamp = |value: f32, max: usize| (value.max(0.) as usize).min(max);
    let (x0, x1) = (clamp(rect[0], width), clamp(rect[0] + rect[2], width));
    let (y0, y1) = (clamp(rect[1], height), clamp(rect[1] + rect[3], height));
    if x0 >= x1 || y0 >= y1 {
        return 0;
    }
    let at = |x: usize, y: usize| &pixels[(y * width + x) * 4..][..3];
    let base = at(x0, y0);
    (y0..y1)
        .step_by(2)
        .flat_map(|y| (x0..x1).step_by(2).map(move |x| (x, y)))
        .filter(|&(x, y)| at(x, y).iter().zip(base).map(|(a, b)| u32::from(a.abs_diff(*b))).sum::<u32>() > 48)
        .count()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agent::tools::browser::live::LiveStep;

    use super::*;

    fn step(call: &str, op: &str, caption: &str, burst: u64, index: usize) -> LiveEvent {
        LiveEvent::Step(LiveStep {
            call_id: call.into(),
            op: op.into(),
            caption: caption.into(),
            action: dove_agent_action(op),
            burst,
            index,
        })
    }

    fn dove_agent_action(op: &str) -> bool {
        matches!(op, "open" | "click")
    }

    fn done(call: &str, read: Option<&str>) -> LiveEvent {
        LiveEvent::Done { call_id: call.into(), ok: true, read: read.map(str::to_owned) }
    }

    fn target() -> LiveTarget {
        LiveTarget { tag: "e5 · button “Bump”".into(), rect: [10., 20., 100., 40.], point: Some((60., 40.)), nearby: None }
    }

    /// open, snapshot, two clicks made together, then a read: the design's
    /// run.
    #[test]
    fn the_caption_follows_the_ops_and_counts_steps() {
        let now = Instant::now();
        let mut model = LiveModel::default();
        assert_eq!(model.caption(), None);
        model.apply(step("o", "open", "Opening localhost:4321", 1, 1), now);
        assert_eq!(model.caption().unwrap(), Caption { text: "Opening localhost:4321".into(), detail: None });
        model.apply(done("o", None), now);
        model.apply(step("s", "snapshot", "Reading the page", 2, 1), now);
        model.apply(done("s", None), now);
        assert_eq!(model.caption().unwrap().text, "Opening localhost:4321", "a finished read gives way to the last action");

        model.apply(LiveEvent::Queued { burst: 3, ops: 1 }, now);
        model.apply(LiveEvent::Queued { burst: 3, ops: 2 }, now);
        model.apply(step("c1", "click", "Clicking e5", 3, 1), now);
        model.apply(LiveEvent::Aim { call_id: "c1".into(), caption: "Clicking “Bump”".into(), target: target() }, now);
        assert_eq!(
            model.caption().unwrap(),
            Caption { text: "Clicking “Bump”".into(), detail: Some("step 1 of 2".into()) }
        );
        assert_eq!(model.dots(), [Dot::Done, Dot::Done, Dot::Running, Dot::Queued]);
        model.apply(done("c1", None), now);
        model.apply(step("c2", "click", "Clicking e5", 3, 2), now);
        model.apply(LiveEvent::Aim { call_id: "c2".into(), caption: "Clicking “Bump”".into(), target: target() }, now);
        model.apply(done("c2", None), now);
        model.apply(step("r", "eval", "Running script", 4, 1), now);
        assert_eq!(model.caption().unwrap().text, "Running script", "the running op is shown");
        model.apply(done("r", Some("Clicks: 2")), now);
        assert_eq!(
            model.caption().unwrap(),
            Caption { text: "Clicking “Bump”".into(), detail: Some("step 2 of 2 · after: Clicks: 2".into()) }
        );
        assert_eq!(model.dots(), [Dot::Done; 5]);
        assert!(model.has_call("c2") && !model.has_call("x"));
    }

    #[test]
    fn the_outline_holds_after_its_op_then_goes() {
        let start = Instant::now();
        let mut model = LiveModel::default();
        model.apply(step("c", "click", "Clicking e5", 1, 1), start);
        model.apply(LiveEvent::Aim { call_id: "c".into(), caption: "Clicking “Bump”".into(), target: target() }, start);
        let later = start + Duration::from_secs(5);
        assert_eq!(model.aim(later).map(|aim| aim.seq), Some(1), "shown while its op runs, however long");
        assert_eq!(model.aim_ends(), None);
        model.apply(done("c", None), later);
        assert!(model.aim(later + HOLD - Duration::from_millis(1)).is_some());
        assert_eq!(model.aim_ends(), Some(later + HOLD));
        assert!(model.aim(later + HOLD).is_none(), "gone after the hold");
        // A failed op's outline holds the same; a new aim replaces it.
        model.apply(step("d", "click", "Clicking e6", 2, 1), later);
        model.apply(LiveEvent::Aim { call_id: "d".into(), caption: "Clicking “Go”".into(), target: target() }, later);
        assert_eq!(model.aim(later).map(|aim| aim.seq), Some(2));
        model.apply(LiveEvent::Done { call_id: "d".into(), ok: false, read: None }, later);
        assert_eq!(model.caption().unwrap().detail.as_deref(), Some("failed"));
        assert_eq!(model.dots().last(), Some(&Dot::Failed));
    }

    #[test]
    fn dots_keep_the_latest() {
        let now = Instant::now();
        let mut model = LiveModel::default();
        for n in 0..9 {
            let call = format!("c{n}");
            model.apply(step(&call, "click", "Clicking", n, 1), now);
            model.apply(done(&call, None), now);
        }
        assert_eq!(model.dots().len(), MAX_DOTS);
    }

    #[test]
    fn tallies_read_as_the_design_says() {
        assert_eq!(
            tally_line(Tally { errors: 0, requests: 2, failed: 0 }),
            ("console 0 errors".to_owned(), "network 2 requests, 0 failed".to_owned())
        );
        assert_eq!(tally_line(Tally { errors: 1, requests: 1, failed: 1 }).0, "console 1 error");
    }

    #[test]
    fn frames_fit_whole_and_centred() {
        assert_eq!(fit((1280., 800.), (640., 400.)), ((0., 0.), 0.5));
        let ((x, y), scale) = fit((1280., 800.), (700., 400.));
        assert_eq!((x, y, scale), (30., 0., 0.5), "wider area: bars left and right");
        let ((x, y), _) = fit((1280., 800.), (640., 500.));
        assert_eq!((x, y), (0., 50.));
    }

    #[test]
    fn the_tag_goes_where_the_page_is_clear() {
        // An outline at 100..140 in a 400 px page: above at 75, below at 145.
        assert_eq!(tag_top(100., 40., 400., |_| 0), 75., "above when both are clear");
        assert_eq!(tag_top(100., 40., 400., |top| if top < 100. { 30 } else { 0 }), 145., "below when text is above");
        assert_eq!(tag_top(100., 40., 400., |top| if top < 100. { 0 } else { 30 }), 75.);
        assert_eq!(tag_top(10., 40., 400., |_| 0), 55., "no room above");
        assert_eq!(tag_top(370., 20., 400., |_| 99), 345., "no room below");
        assert_eq!(tag_top(-5., 410., 400., |_| 0), 5., "an outline over the whole page: inside its top");
    }

    /// The case the browser reel showed: a code field with the total's
    /// line just above and the Checkout button just below. Pixels counted
    /// the button's fill as more than the line and put the tag over the
    /// text; by the page's boxes it goes over the button's fill instead,
    /// and over text only when both sides have some, the side with less.
    #[test]
    fn the_tag_keeps_off_text_rather_than_buttons() {
        // 1:1 page px; the field's outline at 100..140, the tag 200 wide.
        fn place(x: f64, y: f64) -> (f32, f32) {
            (x as f32, y as f32)
        }
        fn cover(nearby: &Nearby) -> impl Fn(f32) -> (f32, f32) + '_ {
            move |top| covered(nearby, place, [0., top - 4., 208., TAG_HEIGHT + 8.])
        }
        let total = [10., 78., 90., 16.];
        let checkout = [10., 150., 120., 34.];
        let mut nearby = Nearby { text: vec![total], controls: vec![checkout] };
        assert_eq!(tag_top(100., 40., 400., cover(&nearby)), 145., "over the button's fill, not the total");
        assert_eq!(covered(&nearby, place, [0., 71., 208., 28.]), (90. * 16., 0.));
        // The button's label is text too: the side with less text wins.
        nearby.text.push([40., 158., 60., 16.]);
        assert_eq!(tag_top(100., 40., 400., cover(&nearby)), 145., "a sliver of the label against the whole line");
        nearby.text[1] = [0., 150., 200., 20.];
        assert_eq!(tag_top(100., 40., 400., cover(&nearby)), 75.);
        // Nothing near: above, as before.
        assert_eq!(tag_top(100., 40., 400., cover(&Nearby::default())), 75.);
        // Scaled into the view: a line at CSS 156..188 is page 78..94.
        let half = |x: f64, y: f64| (x as f32 / 2., y as f32 / 2.);
        let line = Nearby { text: vec![[20., 156., 180., 32.]], controls: Vec::new() };
        assert_eq!(covered(&line, half, [0., 71., 208., 28.]), (90. * 16., 0.));
    }

    #[test]
    fn ink_counts_what_is_drawn() {
        // 8×4 white BGRA, a dark 2×2 block at (4, 2).
        let mut pixels = vec![255u8; 8 * 4 * 4];
        for (x, y) in [(4, 2), (5, 2), (4, 3), (5, 3)] {
            pixels[(y * 8 + x) * 4..][..3].fill(20);
        }
        assert_eq!(ink(&pixels, 8, [0., 0., 8., 2.]), 0, "blank rows");
        assert_eq!(ink(&pixels, 8, [0., 0., 8., 4.]), 1, "the block, sampled every other pixel");
        assert_eq!(ink(&pixels, 8, [20., 20., 4., 4.]), 0, "outside the frame");
    }
}
