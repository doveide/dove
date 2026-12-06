//! The flight bar: the floating glass dock centred at the bottom of the
//! window. Block chips on the left (one per open block), the agent stack
//! after them, then the input area that opens the flight sheet (Ctrl+K).
//! While the sheet is open the caller passes the sheet's live text input
//! in, so typing happens in the bar and the results rise above it.
//!
//! The bar is plain data in, callbacks out: it keeps only the layout of its
//! chips between frames (for the sliding active background and the labels'
//! animated widths) and which chip the pointer is over (for the eased hover).
//!
//! Opening and closing the sheet is one spring: the sparkles turn into the
//! search glyph in the same slot, the placeholder crossfades with the
//! sheet's input (whose text starts exactly where the placeholder's did), and
//! the bar's top-edge highlight fades in. Nothing in the bar changes size.

use std::{cell::Cell, path::PathBuf, rc::Rc, sync::LazyLock, time::Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    chrome::{agent_stack::flock_tile, menu_hold::MenuHold},
    motion,
    panes::file_icon,
    settings::DockLabels,
    theme::{Tokens, tokens},
};

/// Gap between the bar and a sheet rising out of it (the flight sheet, the
/// Projects sheet).
pub const SHEET_GAP: Pixels = px(8.);
/// Space the bar and its sheets keep from the window's sides and top strip.
const WINDOW_MARGIN: Pixels = px(12.);

/// Shown in the input area while the flight sheet is closed.
const PLACEHOLDER: &str = "Ask, run or open anything…";
/// Height of a block chip.
const CHIP_HEIGHT: f32 = 36.;
const CHIP_RADIUS: f32 = 11.;
const ICON_SIZE: f32 = 17.;
/// Longest label a chip shows before it ellipsizes.
const LABEL_MAX_WIDTH: f32 = 160.;
/// Space between a chip's icon and its label (or badge).
const LABEL_GAP: f32 = 7.;
/// Extra right padding a chip takes while its label shows.
const LABEL_PAD: f32 = 4.;
/// Left padding of the sheet's input: gpui-component's `Input` at its
/// default (medium) size pads its text this far in even without its
/// appearance. The bar pulls the input left by it, so its caret and
/// placeholder start where the bar's own placeholder does.
const INPUT_INSET: f32 = 10.;
/// How far the input glyph turns as sparkles become search (a quarter turn),
/// and how small the outgoing glyph shrinks.
const ICON_TURN: f32 = std::f32::consts::FRAC_PI_2;
const ICON_MIN_SCALE: f32 = 0.6;
/// An agent chip's worker dots (the frame's `w1`, `w2`): their size, how
/// many are drawn before a `+N` takes over, and a waiting worker's opacity.
const WORKER_DOT: f32 = 5.;
const MAX_WORKER_DOTS: usize = 5;
const WAITING_DOT: f32 = 0.533;

/// What a block chip is drawn with.
#[derive(Clone)]
pub enum ChipIcon {
    /// The file-type icon of this path (brand glyph and colour).
    File(PathBuf),
    Lucide(IconName),
    /// Flock's logo: its chat blocks.
    Flock,
}

/// One block in the bar.
#[derive(Clone)]
pub struct BlockChip {
    /// The block's entity, handed back in [`FlightBar::on_chip`].
    pub id: EntityId,
    pub icon: ChipIcon,
    pub label: SharedString,
    /// Names the block on hover (agent blocks: the agent and its title).
    pub tooltip: Option<SharedString>,
    /// The focused block: it sits on the raised background.
    pub active: bool,
    /// A count bubble (e.g. changed files) and its colour.
    pub badge: Option<(usize, Hsla)>,
    /// A job runs in the block (a build, an agent's workers): its label
    /// shows whatever the label setting, and its icon takes the accent.
    pub live: bool,
    /// An agent block's running workers, one dot each: `true` for one at
    /// work, `false` for one waiting.
    pub workers: Vec<bool>,
}

/// Which button clicked a chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipClick {
    /// Left click: focus the block.
    Primary,
    /// Right click: open the block's dock menu.
    Secondary,
}

type ChipHandler = Rc<dyn Fn(EntityId, ChipClick, Bounds<Pixels>, &mut Window, &mut App)>;
type LayoutHandler = Rc<dyn Fn(EntityId, Bounds<Pixels>, &mut Window, &mut App)>;
type InputHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// The floating dock bar. Build it every frame from cached data:
///
/// ```ignore
/// FlightBar::new(self.chips.clone())
///     .labels(settings.dock_labels)
///     .pressed(self.menu_chip)
///     .input(palette.is_open().then(|| palette.input_element()))
///     .agents(Some(self.agent_stack.clone().into_any_element()))
///     .on_chip(move |id, click, bounds, window, cx| ...)
///     .on_chip_layout(move |id, bounds, window, cx| ...)
///     .on_input(move |window, cx| ...)
/// ```
///
/// The caller positions it: absolutely, horizontally centred,
/// `t.dock_bar_bottom` above the window's bottom edge.
#[derive(IntoElement)]
pub struct FlightBar {
    chips: Rc<[BlockChip]>,
    labels: DockLabels,
    pressed: Option<EntityId>,
    input: Option<AnyElement>,
    agents: Option<AnyElement>,
    on_chip: Option<ChipHandler>,
    on_chip_layout: Option<LayoutHandler>,
    on_input: Option<InputHandler>,
}

impl FlightBar {
    /// A bar showing `chips` in order. Pass an `Rc<[BlockChip]>` kept on the
    /// caller to avoid rebuilding the list each frame.
    pub fn new(chips: impl Into<Rc<[BlockChip]>>) -> Self {
        Self {
            chips: chips.into(),
            labels: DockLabels::default(),
            pressed: None,
            input: None,
            agents: None,
            on_chip: None,
            on_chip_layout: None,
            on_input: None,
        }
    }

    /// The dock's agent stack, drawn after the chips (before the divider).
    pub fn agents(mut self, agents: Option<AnyElement>) -> Self {
        self.agents = agents;
        self
    }

    /// Which chips show their text label.
    pub fn labels(mut self, labels: DockLabels) -> Self {
        self.labels = labels;
        self
    }

    /// The chip whose dock menu is open, drawn pressed (clay tint and stroke).
    pub fn pressed(mut self, chip: Option<EntityId>) -> Self {
        self.pressed = chip;
        self
    }

    /// The live text input of the open flight sheet, or `None` while it is
    /// closed (the bar then shows its placeholder and opens the sheet on click).
    pub fn input(mut self, input: Option<AnyElement>) -> Self {
        self.input = input;
        self
    }

    /// Called when a chip is clicked (left: `Primary`, right: `Secondary`),
    /// with the chip's bounds in window coordinates.
    pub fn on_chip(
        mut self,
        handler: impl Fn(EntityId, ChipClick, Bounds<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_chip = Some(Rc::new(handler));
        self
    }

    /// Called after layout when a chip moved or resized, with its new bounds
    /// in window coordinates (e.g. to keep a popover pointing at it). It runs
    /// during prepaint; the bar asks for another frame, so views updated
    /// from it redraw on that one.
    pub fn on_chip_layout(
        mut self,
        handler: impl Fn(EntityId, Bounds<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_chip_layout = Some(Rc::new(handler));
        self
    }

    /// Called when the input area is clicked while the sheet is closed.
    pub fn on_input(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_input = Some(Rc::new(handler));
        self
    }
}

type BoundsSlot = Rc<Cell<Option<Bounds<Pixels>>>>;

/// Where one chip and its label were laid out in the last frame.
#[derive(Clone, Default)]
struct ChipSlots {
    chip: BoundsSlot,
    /// The label at its natural width, so it can spring open to it.
    label: BoundsSlot,
}

/// What the bar remembers between frames.
#[derive(Default)]
struct BarState {
    /// The chip row, so chip bounds can be made row-relative.
    row: BoundsSlot,
    /// Each chip's bounds in the last layout, by block.
    chips: Vec<(EntityId, ChipSlots)>,
    hovered: Option<EntityId>,
    /// The chip last pressed (its dock menu opens, or its block takes
    /// focus): its tooltip stays away while the menu is open and until the
    /// pointer has left it. Its hold, and the menu's generation.
    hold: Option<(EntityId, MenuHold, u64)>,
}

impl BarState {
    fn slot(&mut self, id: EntityId) -> ChipSlots {
        if let Some((_, slots)) = self.chips.iter().find(|(chip, _)| *chip == id) {
            return slots.clone();
        }
        let slots = ChipSlots::default();
        self.chips.push((id, slots.clone()));
        slots
    }

    fn bounds(&self, id: EntityId) -> Option<Bounds<Pixels>> {
        self.chips
            .iter()
            .find(|(chip, _)| *chip == id)
            .and_then(|(_, slots)| slots.chip.get())
    }

    fn retain(&mut self, chips: &[BlockChip]) {
        self.chips.retain(|(id, _)| chips.iter().any(|chip| chip.id == *id));
        if self.hovered.is_some_and(|id| !chips.iter().any(|chip| chip.id == id)) {
            self.hovered = None;
        }
    }

    /// Chip `id` was pressed.
    fn press(&mut self, id: EntityId) {
        let mut hold = MenuHold::default();
        let generation = hold.opened();
        self.hold = Some((id, hold, generation));
    }

    /// The chip whose dock menu is open now (`pressed`): a held chip whose
    /// menu closed lets its tooltip back a moment later, once the pointer
    /// is off it.
    fn sync_menu(&mut self, pressed: Option<EntityId>, now: Instant) {
        if let Some((id, hold, generation)) = &mut self.hold {
            if pressed != Some(*id) {
                hold.closed(*generation, now);
            }
            if hold.allows_card(now) {
                self.hold = None;
            }
        }
    }

    fn hover_hold(&mut self, id: EntityId, hovered: bool, now: Instant) {
        if let Some((held, hold, _)) = &mut self.hold
            && *held == id
        {
            hold.hover(hovered);
            if hold.allows_card(now) {
                self.hold = None;
            }
        }
    }

    fn allows_tooltip(&self, id: EntityId, now: Instant) -> bool {
        self.hold.is_none_or(|(held, hold, _)| held != id || hold.allows_card(now))
    }
}

impl RenderOnce for FlightBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let state = window.use_keyed_state("dove-flight-bar", cx, |_, _| BarState::default());
        state.update(cx, |state, _| {
            state.retain(&self.chips);
            state.sync_menu(self.pressed, Instant::now());
        });

        let (row_slot, hovered, active_bounds) = {
            let state = state.read(cx);
            let active = self.chips.iter().find(|chip| chip.active).map(|chip| chip.id);
            (
                state.row.clone(),
                state.hovered,
                active.and_then(|id| state.bounds(id)),
            )
        };

        // The active chip's raised background is one element that springs
        // to whichever chip is active, so switching blocks slides it across.
        // While the sheet is open focus is in the bar's input, so it fades out.
        let open = self.input.is_some();
        let slider = active_bounds.zip(row_slot.get()).map(|(chip, row)| {
            div()
                .absolute()
                .top(chip.origin.y - row.origin.y)
                .h(chip.size.height)
                .rounded(px(CHIP_RADIUS))
                .bg(t.panel_bg)
                // Design: `0 2 6` at 13%; the theme's shadow ink is 20%.
                .shadow(vec![
                    BoxShadow::new(px(0.), px(2.), t.shadow.opacity(0.67)).blur_radius(px(6.)),
                ])
                .with_spring(
                    "dove-flight-slider-x",
                    SpringAnimation::new(motion::spring_move()).to(chip.origin.x - row.origin.x),
                    |slider, x| slider.left(x),
                )
                .with_spring(
                    "dove-flight-slider-w",
                    SpringAnimation::new(motion::spring_move()).to(chip.size.width),
                    |slider, width| slider.map_element(|slider| slider.w(width)),
                )
                .with_spring(
                    "dove-flight-slider-shown",
                    SpringAnimation::new(motion::spring_move()).to(if open { 0f32 } else { 1f32 }),
                    |slider, shown| {
                        let shown = shown.clamp(0., 1.);
                        slider.map_element(|slider| slider.map_element(|slider| slider.opacity(shown)))
                    },
                )
        });

        // Nothing before the input (no project open): no divider either.
        let lone_input = self.chips.is_empty() && self.agents.is_none();
        let chips = h_flex()
            .relative()
            .flex_none()
            .gap(px(4.))
            .children(slider)
            .children(self.chips.iter().map(|chip| {
                render_chip(
                    chip,
                    ChipContext {
                        t: &t,
                        state: &state,
                        labels: self.labels,
                        pressed: self.pressed == Some(chip.id),
                        hovered: hovered == Some(chip.id),
                        on_chip: self.on_chip.as_ref(),
                        on_chip_layout: self.on_chip_layout.as_ref(),
                    },
                    cx,
                )
            }))
            .child(bounds_probe(row_slot));

        let open_target = if open { 1f32 } else { 0f32 };
        let accent = t.accent;
        // The glyph slot never changes size: both glyphs sit in it, and one
        // spring turns and shrinks the outgoing one while the incoming one
        // turns and grows into place.
        let icon_slot = div()
            .relative()
            .flex_none()
            .size(px(ICON_SIZE))
            .with_spring(
                "dove-flight-input-icon",
                SpringAnimation::new(motion::spring_move()).to(open_target),
                move |slot, p| {
                    let p = p.clamp(0., 1.);
                    let shrink = 1. - ICON_MIN_SCALE;
                    slot.children(input_glyph(IconName::Sparkles, accent, 1. - p, p * ICON_TURN, 1. - shrink * p))
                        .children(input_glyph(
                            IconName::Search,
                            accent,
                            p,
                            (p - 1.) * ICON_TURN,
                            ICON_MIN_SCALE + shrink * p,
                        ))
                },
            );

        // The field: the sheet's input while it is open, under the bar's
        // placeholder, which fades out over it (and back in on close).
        let muted = t.text_muted;
        let field = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .when_some(self.input, |field, input| {
                field.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .ml(px(-INPUT_INSET))
                        .flex()
                        .items_center()
                        .child(input)
                        .with_spring(
                            "dove-flight-input-in",
                            SpringAnimation::new(motion::spring_move()).to(1f32).from(0f32),
                            |input, p| input.opacity(p.clamp(0., 1.)),
                        ),
                )
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(14.))
                            .text_color(muted)
                            .child(PLACEHOLDER),
                    )
                    .with_spring(
                        "dove-flight-placeholder",
                        SpringAnimation::new(motion::spring_move()).to(1. - open_target),
                        |placeholder, shown| placeholder.opacity(shown.clamp(0., 1.)),
                    ),
            );

        // The design lays the icon, text and key chips out in the bar's own
        // 4px gap, with 4px and 2px spacers (icon to text 12, last key to
        // the padding 6).
        let input_area = h_flex()
            .id("dove-flight-input")
            .flex_1()
            .min_w_0()
            .h_full()
            .gap(px(4.))
            .child(icon_slot)
            .child(div().flex_none().w(px(4.)))
            .child(field)
            .child(
                h_flex()
                    .flex_none()
                    .pl(px(4.))
                    .gap(px(4.))
                    .child(key_chip(crate::actions::secondary_name!(), &t))
                    .child(key_chip("K", &t)),
            )
            .child(div().flex_none().w(px(2.)))
            .when(!open, |area| {
                area.cursor_text().when_some(self.on_input, |area, on_input| {
                    area.on_click(move |_, window, cx| on_input(window, cx))
                })
            });

        // Open, the bar also catches light on its top edge: design
        // `inset 0 1 0` in white at 67%. It fades with the same spring.
        let bar_shadow = t.bar_shadow.clone();
        let highlight = t.glass_border.opacity(0.83);
        h_flex()
            .occlude()
            .w(bar_width(window.viewport_size().width, &t))
            .h(t.dock_bar_height)
            .px(px(10.))
            .gap(px(4.))
            .rounded(t.radius_bar)
            .backdrop_blur(t.glass_blur)
            .bg(t.glass_bg)
            .border_1()
            .border_color(t.glass_border)
            .font_family(t.ui_font.clone())
            .child(chips)
            .children(self.agents)
            .when(!lone_input, |bar| {
                bar.child(div().flex_none().w(px(1.)).h(px(24.)).bg(t.border_strong))
                    .child(div().flex_none().w(px(6.)))
            })
            .child(input_area)
            .with_spring(
                "dove-flight-open",
                SpringAnimation::new(motion::spring_move()).to(open_target),
                move |bar, p| {
                    let p = p.clamp(0., 1.);
                    bar.shadow(if p > 0.001 {
                        vec![
                            bar_shadow,
                            BoxShadow::new(px(0.), px(1.), highlight.opacity(p)).inset(),
                        ]
                    } else {
                        vec![bar_shadow]
                    })
                },
            )
    }
}

/// One of the two glyphs in the input's icon slot, drawn at `opacity`,
/// turned by `rotation` radians and scaled by `scale` about its centre.
fn input_glyph(name: IconName, color: Hsla, opacity: f32, rotation: f32, scale: f32) -> Option<Icon> {
    (opacity > 0.001).then(|| {
        Icon::new(name)
            .absolute()
            .top_0()
            .left_0()
            .size(px(ICON_SIZE))
            .text_color(color)
            .opacity(opacity)
            .transform(Transformation::rotate(radians(rotation)).with_scaling(size(scale, scale)))
    })
}

struct ChipContext<'a> {
    t: &'a Tokens,
    state: &'a Entity<BarState>,
    labels: DockLabels,
    pressed: bool,
    hovered: bool,
    on_chip: Option<&'a ChipHandler>,
    on_chip_layout: Option<&'a LayoutHandler>,
}

fn render_chip(chip: &BlockChip, ctx: ChipContext, cx: &mut App) -> AnyElement {
    let t = ctx.t;
    let id = chip.id;
    let show_label = chip.live
        || match ctx.labels {
            DockLabels::Active => chip.active,
            DockLabels::All => true,
            DockLabels::None => false,
        };
    let ChipSlots { chip: slot, label: label_slot } = ctx.state.update(cx, |state, _| state.slot(id));
    let size = px(ICON_SIZE);
    let icon = match &chip.icon {
        ChipIcon::File(path) => file_icon(path, t.text_secondary, t).flex_none().size(size).into_any_element(),
        ChipIcon::Lucide(name) => Icon::new(*name)
            .text_color(if chip.live { t.accent } else { t.text_secondary })
            .flex_none()
            .size(size)
            .into_any_element(),
        ChipIcon::Flock => flock_tile(size, px(5.), t).into_any_element(),
    };
    // One clay dot per running worker, a waiting one faded; each fades in
    // when its worker starts and eases between the two.
    let accent = t.accent;
    let dots = chip.workers.iter().take(MAX_WORKER_DOTS).enumerate().map(move |(ix, &working)| {
        div()
            .flex_none()
            .ml(px(LABEL_GAP))
            .size(px(WORKER_DOT))
            .rounded_full()
            .with_spring(
                ElementId::NamedInteger("dove-flight-chip-worker".into(), id.as_u64().wrapping_mul(64).wrapping_add(ix as u64)),
                SpringAnimation::new(motion::spring_move())
                    .to(if working { 1f32 } else { WAITING_DOT })
                    .from(0f32),
                move |dot, p| dot.bg(accent.opacity(p.clamp(0., 1.))),
            )
    });
    let more_workers = chip.workers.len().saturating_sub(MAX_WORKER_DOTS);
    let more_workers = (more_workers > 0).then(|| {
        div()
            .flex_none()
            .ml(px(LABEL_GAP - 2.))
            .font_family(t.mono_font.clone())
            .text_size(px(10.5))
            .text_color(t.accent)
            .child(SharedString::from(format!("+{more_workers}")))
    });

    // The label is always laid out at its natural width (measured into
    // `label_slot`) and shown through a clip that springs between none and
    // all of it, so a chip gaining or losing its label grows or shrinks
    // smoothly and its neighbours and the slider follow. Settled open, the
    // clip has no width of its own, so a label that changes is never cut.
    let shown_target = if show_label { 1f32 } else { 0f32 };
    let natural = label_slot.get().map(|bounds| bounds.size.width);
    let label = h_flex()
        .flex_none()
        .h_full()
        .overflow_hidden()
        .child(
            h_flex()
                .relative()
                .flex_none()
                .pl(px(LABEL_GAP))
                .child(
                    div()
                        .max_w(px(LABEL_MAX_WIDTH))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if chip.active || chip.live { t.text } else { t.text_secondary })
                        .child(chip.label.clone()),
                )
                .child(bounds_probe(label_slot)),
        )
        .with_spring(
            ("dove-flight-chip-label", id),
            SpringAnimation::new(motion::spring_move()).to(shown_target),
            move |label, shown| {
                let shown = shown.clamp(0., 1.);
                let label = label.opacity(shown * shown);
                if shown >= 1. {
                    label
                } else {
                    label.w(natural.map_or(px(0.), |width| width * shown))
                }
            },
        );
    // The right padding grows with the label (the design's 12 with a label,
    // 8 without, each less the 1px stroke), on the same spring.
    let pad_spring = SpringAnimation::new(motion::spring_move()).to(shown_target);
    let pad = |shown: f32| px(8. - 1. + LABEL_PAD * shown.clamp(0., 1.));

    // The chip keeps a 1px stroke (transparent unless pressed) so pressing
    // never resizes it; the padding is the design's less that stroke.
    let chip_el = h_flex()
        .id(("dove-flight-chip", id))
        .relative()
        .flex_none()
        .h(px(CHIP_HEIGHT))
        .pl(px(8. - 1.))
        .rounded(px(CHIP_RADIUS))
        // A transparent stroke keeps the size fixed when the pressed stroke shows.
        .border_1()
        .border_color(transparent_black())
        .cursor_pointer()
        // The chip itself already handles hover (for its background), and an
        // element can carry only one hover handler, so the tooltip lives on
        // the icon. Not while the chip's dock menu is open, nor after it
        // until the pointer has left the chip.
        .child(match chip.tooltip.clone() {
            Some(tooltip) => div()
                .id(("dove-flight-chip-tip", id))
                .flex_none()
                .child(icon)
                .when(!ctx.pressed && ctx.state.read(cx).allows_tooltip(id, Instant::now()), |tip| {
                    tip.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                })
                .into_any_element(),
            None => icon.into_any_element(),
        })
        .child(label)
        .children(dots)
        .children(more_workers)
        .when_some(chip.badge, |el, (count, color)| {
            el.child(
                div()
                    .flex_none()
                    .ml(px(LABEL_GAP))
                    .min_w(px(16.))
                    .h(px(16.))
                    .px(px(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(color)
                    .text_size(px(9.5))
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.on_primary)
                    .child(count_label(count)),
            )
        })
        .child({
            let on_layout = ctx.on_chip_layout.cloned();
            probe(slot.clone(), move |bounds, window, cx| {
                if let Some(on_layout) = on_layout {
                    on_layout(id, bounds, window, cx);
                }
            })
        })
        .on_hover({
            let state = ctx.state.clone();
            move |hovered, _, cx| {
                state.update(cx, |state, cx| {
                    state.hover_hold(id, *hovered, Instant::now());
                    let next = if *hovered {
                        Some(id)
                    } else if state.hovered == Some(id) {
                        None
                    } else {
                        state.hovered
                    };
                    if next != state.hovered {
                        state.hovered = next;
                        cx.notify();
                    }
                });
            }
        })
        .when_some(ctx.on_chip.cloned(), |el, on_chip| {
            let on_secondary = on_chip.clone();
            let secondary_slot = slot.clone();
            let (primary_state, secondary_state) = (ctx.state.clone(), ctx.state.clone());
            // A chip can only be clicked once it has been laid out.
            el.on_click(move |_, window, cx| {
                if let Some(bounds) = slot.get() {
                    primary_state.update(cx, |state, _| state.press(id));
                    on_chip(id, ChipClick::Primary, bounds, window, cx);
                }
            })
            .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                cx.stop_propagation();
                if let Some(bounds) = secondary_slot.get() {
                    secondary_state.update(cx, |state, _| state.press(id));
                    on_secondary(id, ChipClick::Secondary, bounds, window, cx);
                }
            })
        });

    if ctx.pressed {
        return chip_el
            .bg(t.accent_tint)
            .border_color(t.accent_border)
            .with_spring(("dove-flight-chip-pad", id), pad_spring, move |el, shown| el.pr(pad(shown)))
            .into_any_element();
    }
    let hover_bg = t.hover_bg;
    let hover = if ctx.hovered && !chip.active { 1f32 } else { 0f32 };
    chip_el
        .with_spring(
            ("dove-flight-chip-hover", id),
            SpringAnimation::new(motion::spring_move()).to(hover),
            move |el, amount| el.bg(hover_bg.opacity(amount.clamp(0., 1.))),
        )
        .with_spring(("dove-flight-chip-pad", id), pad_spring, move |el, shown| {
            el.map_element(|el| el.pr(pad(shown)))
        })
        .into_any_element()
}

/// The bar's width in a window `window_width` wide: its design width,
/// narrowed to keep [`WINDOW_MARGIN`] from either side.
pub fn bar_width(window_width: Pixels, t: &Tokens) -> Pixels {
    t.dock_bar_width.min(window_width - WINDOW_MARGIN * 2.).max(px(0.))
}

/// The size of a sheet rising out of the bar in a `viewport` window: its
/// design size, narrowed like the bar and lowered to fit between the top
/// strip and the bar, so no part of it leaves the window.
pub fn sheet_size(viewport: Size<Pixels>, t: &Tokens) -> Size<Pixels> {
    let width = t.sheet_width.min(viewport.width - WINDOW_MARGIN * 2.).max(px(0.));
    let bar_top = t.dock_bar_bottom + t.dock_bar_height;
    let room = viewport.height - bar_top - SHEET_GAP - t.top_strip_height - WINDOW_MARGIN;
    size(width, t.sheet_max_height.min(room).max(px(0.)))
}

/// A keycap: `Ctrl`, `K`, or an arrow icon.
pub fn key_chip(content: impl IntoElement, t: &Tokens) -> Div {
    div()
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded(px(5.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_strong)
        .font_family(t.mono_font.clone())
        .text_size(px(10.5))
        .line_height(px(14.))
        .text_color(t.text_secondary)
        .child(content)
}

/// Records the bounds its parent was laid out at into `slot` (the parent must
/// be `relative`), and asks for another frame when they changed so elements
/// positioned from them (sliding highlights) catch up. `slot` must outlive
/// the frame: one made anew each render always reads as changed, and the
/// window then redraws without end (use [`bounds_recorder`] for those).
pub(crate) fn bounds_probe(slot: Rc<Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement {
    probe(slot, |_, _, _| {})
}

/// Records the bounds its parent was laid out at into `slot` (the parent must
/// be `relative`) for a handler that reads them later (a hover, a click).
/// Nothing drawn depends on them, so it asks for no frame.
pub(crate) fn bounds_recorder(slot: Rc<Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement {
    canvas(move |bounds, _, _| slot.set(Some(bounds)), |_, _, _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}

/// [`bounds_probe`] that also calls `changed` with the new bounds.
fn probe(
    slot: BoundsSlot,
    changed: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            if slot.get() != Some(bounds) {
                slot.set(Some(bounds));
                window.request_animation_frame();
                changed(bounds, window, cx);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// `count` as a badge label without allocating per frame: `0`–`99`, then `99+`.
fn count_label(count: usize) -> SharedString {
    static LABELS: LazyLock<Vec<SharedString>> =
        LazyLock::new(|| (0..100).map(|n| SharedString::from(n.to_string())).collect());
    LABELS
        .get(count)
        .cloned()
        .unwrap_or_else(|| SharedString::new_static("99+"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_chips_tooltip_stays_away_while_its_menu_is_open_and_until_the_pointer_leaves() {
        let (chip, other) = (EntityId::from(1u64), EntityId::from(2u64));
        let now = Instant::now();
        let later = now + crate::chrome::menu_hold::AFTER_CLOSE * 4;
        let mut state = BarState::default();
        state.hover_hold(chip, true, now);
        assert!(state.allows_tooltip(chip, now));
        // Right-click: the dock menu opens on this chip.
        state.press(chip);
        state.sync_menu(Some(chip), now);
        assert!(!state.allows_tooltip(chip, now));
        assert!(state.allows_tooltip(other, now));
        // Up into the menu and back while it is open.
        state.hover_hold(chip, false, now);
        state.sync_menu(Some(chip), later);
        state.hover_hold(chip, true, later);
        assert!(!state.allows_tooltip(chip, later));
        // The menu closes with the pointer on the chip.
        state.sync_menu(None, later);
        assert!(!state.allows_tooltip(chip, later));
        let much_later = later + crate::chrome::menu_hold::AFTER_CLOSE * 4;
        assert!(!state.allows_tooltip(chip, much_later), "until the pointer leaves");
        state.hover_hold(chip, false, much_later);
        assert!(state.allows_tooltip(chip, much_later));
    }

    #[test]
    fn a_press_without_a_menu_holds_the_tooltip_until_the_pointer_leaves() {
        let chip = EntityId::from(7u64);
        let now = Instant::now();
        let later = now + crate::chrome::menu_hold::AFTER_CLOSE * 4;
        let mut state = BarState::default();
        state.press(chip);
        state.sync_menu(None, now);
        assert!(!state.allows_tooltip(chip, later));
        state.hover_hold(chip, false, later);
        assert!(state.allows_tooltip(chip, later));
    }
}
