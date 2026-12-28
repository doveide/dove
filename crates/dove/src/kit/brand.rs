//! Dove's mark, the origami dove ("new dove" Socials: 189762 on dark, 189773
//! on light, 189784 one colour), and its tile.
//!
//! The folded mark is drawn as three one-colour layers tinted with the
//! version's colours: the silhouette, then the lightest pieces (front wing,
//! head, tail) and the middle ones (beak, belly), so it stays sharp at any
//! size (`tools/brand` cuts the layers from the design's SVGs). Below
//! [`FOLDS_FROM`] the folds can't be seen and the mark is one colour, as the
//! app icon does at 24 and 16 px (189400) and the top bar's tile (189373).

use dove_agents::{AgentInfo, Subagent};
use gpui_kit::*;

use crate::theme::Tokens;

/// The mark's height for its width (the components' 340 × 335.9).
const ASPECT: f32 = 335.9 / 340.;
/// From this width up the mark shows its folds (the 32 px app icon's mark
/// is 20.48 wide).
const FOLDS_FROM: f32 = 20.;

const SILHOUETTE: &str = "brand/dove-mark-one-colour.svg";
const FOLDS: &str = "brand/dove-mark-folds.svg";
const SHADE: &str = "brand/dove-mark-shade.svg";

/// What the mark sits on, which picks its version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    Dark,
    Light,
}

impl Ground {
    /// The theme's own background.
    pub fn of(t: &Tokens) -> Self {
        if t.dark { Ground::Dark } else { Ground::Light }
    }

    /// The silhouette's, the folds' and the shade's colours; the silhouette's
    /// alone is the one-colour mark's (white on dark, near-black on light).
    fn colors(self, t: &Tokens) -> [Hsla; 3] {
        match self {
            Ground::Dark => t.brand_mark_dark,
            Ground::Light => t.brand_mark_light,
        }
    }

    fn one_colour(self, t: &Tokens) -> Hsla {
        self.colors(t)[1]
    }
}

/// The mark, `width` wide, in its version for `ground`.
pub fn dove_mark(width: f32, ground: Ground, t: &Tokens) -> Div {
    let (w, h) = (px(width), px(width * ASPECT));
    let layer = |path: &'static str, color: Hsla| svg().path(path).absolute().top_0().left_0().w(w).h(h).text_color(color);
    let mark = div().relative().flex_none().w(w).h(h);
    if width < FOLDS_FROM {
        return mark.child(layer(SILHOUETTE, ground.one_colour(t)));
    }
    let [silhouette, folds, shade] = ground.colors(t);
    mark.child(layer(SILHOUETTE, silhouette)).child(layer(FOLDS, folds)).child(layer(SHADE, shade))
}

/// The mark on its tile, `size` square with corners of `radius`: a light
/// tile in the dark theme and a near-black one in the light theme, as the app
/// icon (the start page, the first-run welcome, the tray card).
pub fn dove_tile(size: f32, radius: f32, mark_width: f32, t: &Tokens) -> Div {
    let ground = if t.dark { Ground::Light } else { Ground::Dark };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(radius))
        .bg(t.brand_tile_bg)
        .child(dove_mark(mark_width, ground, t))
}

/// At this size and below Flock's logo uses the optical-size cut of its
/// mark: larger doves, closer together.
const FLOCK_SMALL: f32 = 18.;

/// What an agent's round logo shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentMark {
    /// Flock's three doves, cream on clay: its lead and every one of its
    /// workers (they tell apart by name and status dot).
    Flock,
    /// Another agent's initials on the accent tint ("Claude Code" → "CC").
    Initials(SharedString),
}

impl AgentMark {
    /// The mark of a session running `info`'s agent.
    pub fn of(info: &AgentInfo) -> Self {
        if is_flock(info) { Self::Flock } else { Self::Initials(initials(&info.name)) }
    }

    /// The mark of `worker`, a subagent of a session running `lead`'s agent:
    /// a Flock worker's (it runs an agent definition) is Flock's, another
    /// agent's subagent shows its agent's.
    pub fn of_worker(lead: &AgentInfo, worker: &Subagent) -> Self {
        if worker.agent.is_some() { Self::Flock } else { Self::of(lead) }
    }
}

/// Whether `info` is Flock, dove's own agent.
pub fn is_flock(info: &AgentInfo) -> bool {
    &*info.name == dove_agents::native::NAME
}

/// An agent's logo as a round tile of `size`: Flock's mark, or another
/// agent's initials on the accent tint.
pub fn agent_logo(info: &AgentInfo, size: Pixels, t: &Tokens) -> AnyElement {
    mark_logo(AgentMark::of(info), size, t)
}

/// A subagent's logo (see [`AgentMark::of_worker`]).
pub fn worker_logo(lead: &AgentInfo, worker: &Subagent, size: Pixels, t: &Tokens) -> AnyElement {
    mark_logo(AgentMark::of_worker(lead, worker), size, t)
}

fn mark_logo(mark: AgentMark, size: Pixels, t: &Tokens) -> AnyElement {
    match mark {
        AgentMark::Flock => flock_logo(size, t),
        AgentMark::Initials(initials) => div()
            .flex_none()
            .size(size)
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .overflow_hidden()
            .bg(t.accent_tint)
            .text_color(t.accent)
            .text_size(size * 0.4)
            .font_weight(FontWeight::SEMIBOLD)
            .child(initials)
            .into_any_element(),
    }
}

/// Flock's logo as a disc of `size`: three cream doves in a V on clay.
pub fn flock_logo(size: Pixels, t: &Tokens) -> AnyElement {
    flock_base(size, t).rounded_full().into_any_element()
}

/// Flock's logo as a rounded square of `size` with corners of `radius`:
/// its chat block's icon and the palette's Flock rows.
pub fn flock_tile(size: Pixels, radius: Pixels, t: &Tokens) -> Div {
    flock_base(size, t).rounded(radius)
}

fn flock_base(size: Pixels, t: &Tokens) -> Div {
    let mark = if size <= px(FLOCK_SMALL) { "brand/flock-mark-small.svg" } else { "brand/flock-mark.svg" };
    div().flex_none().size(size).overflow_hidden().bg(t.flock_tile).child(svg().path(mark).size(size).text_color(t.flock_mark))
}

/// "Flock" → "F", "Code Review" → "CR".
fn initials(name: &str) -> SharedString {
    let initials: String = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    initials.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dove_agents::{Status, Usage};
    use std::prelude::rust_2024::test;

    #[test]
    fn initials_take_two_words() {
        assert_eq!(initials("Code Review").as_ref(), "CR");
        assert_eq!(initials("Flock").as_ref(), "F");
        assert_eq!(initials("qwen-code").as_ref(), "QC");
    }

    fn info(name: &str) -> AgentInfo {
        AgentInfo {
            name: name.into(),
            description: "".into(),
            version: None,
            install: dove_agents::InstallState::Installed,
            signed_in: None,
        }
    }

    fn subagent(name: &str, agent: Option<&str>) -> Subagent {
        Subagent {
            id: name.into(),
            name: name.into(),
            task: String::new(),
            status: Status::Working,
            usage: Usage::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: agent.map(Into::into),
            node: None,
            isolated: false,
            ran_ms: None,
        }
    }

    #[test]
    fn flock_leads_and_workers_show_flocks_mark() {
        let flock = info(dove_agents::native::NAME);
        assert_eq!(AgentMark::of(&flock), AgentMark::Flock);
        // Every worker, whatever its agent definition, even without one.
        assert_eq!(AgentMark::of_worker(&flock, &subagent("Routes", Some("worker"))), AgentMark::Flock);
        assert_eq!(AgentMark::of_worker(&flock, &subagent("Review1", Some("reviewer"))), AgentMark::Flock);
        assert_eq!(AgentMark::of_worker(&flock, &subagent("Helper", None)), AgentMark::Flock);
        // Other agents keep their initials, their subagents too.
        let claude = info("Claude Code");
        assert_eq!(AgentMark::of(&claude), AgentMark::Initials("CC".into()));
        assert_eq!(AgentMark::of_worker(&claude, &subagent("explore", None)), AgentMark::Initials("CC".into()));
        assert_eq!(AgentMark::of(&info("Flockish")), AgentMark::Initials("F".into()));
    }
}
