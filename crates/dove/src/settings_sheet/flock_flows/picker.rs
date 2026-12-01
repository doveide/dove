//! "Start a flow" (`flock-flow-basic-templates.png`, right): the six
//! templates as cards with painted thumbnails, "Or import a flow file
//! (.dove-flow)", Cancel and "Use this template ↵". A modal over the window;
//! the host draws the entity and handles [`TemplatePickerEvent`]s: Settings ›
//! Models & roles makes a new flow of the pick, the flow editor's Templates
//! button replaces its graph.
//!
//! Keys: arrows move the selection, Enter uses it, Esc cancels;
//! double-clicking a card uses it.

use std::{path::PathBuf, sync::Arc, time::Duration};

use dove_flow::{
    model::{Flow, Graph},
    templates::{TEMPLATES, template},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    counts,
    thumb::{ThumbStyle, thumbnail},
};
use crate::{
    motion,
    theme::{Tokens, tokens},
};

// Sizes from the design (3000 px wide at 2×, read in logical px).
const WIDTH: f32 = 732.;
const PAD: f32 = 24.;
const COLUMNS: usize = 3;
const GAP: f32 = 14.;
const CARD_HEIGHT: f32 = 274.;
const CARD_PAD: f32 = 10.;
const THUMB_HEIGHT: f32 = 130.;
const RADIUS: f32 = 14.;
const CARD_RADIUS: f32 = 10.;
const THUMB_RADIUS: f32 = 7.;
const FADE_IN: Duration = Duration::from_millis(160);
const RISE: f32 = 10.;

pub enum TemplatePickerEvent {
    /// Use template `template` (`reverse-engineering`): `flow` is it, with no
    /// id or rev yet.
    Picked { template: &'static str, flow: Flow },
    /// Import this `.dove-flow` file.
    Imported { path: PathBuf },
    Cancelled,
}

struct Card {
    id: &'static str,
    name: &'static str,
    blurb: &'static str,
    graph: Option<Arc<Graph>>,
    /// "4 agents", "7 agents · 2 swarms".
    meta: SharedString,
}

pub struct TemplatePicker {
    cards: Vec<Card>,
    selected: usize,
    focus: FocusHandle,
    generation: u64,
}

impl EventEmitter<TemplatePickerEvent> for TemplatePicker {}

impl Focusable for TemplatePicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TemplatePicker {
    /// The picker with `selected` (a template id) chosen; focus it to take
    /// the keys.
    pub fn new(selected: Option<&str>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cards: Vec<Card> = TEMPLATES
            .iter()
            .map(|entry| {
                let flow = template(entry.id);
                let meta = flow.as_ref().map(|flow| counts(flow).into()).unwrap_or_default();
                Card { id: entry.id, name: entry.name, blurb: entry.blurb, graph: flow.map(|flow| Arc::new(flow.graph)), meta }
            })
            .collect();
        let selected = selected.and_then(|id| cards.iter().position(|card| card.id == id)).unwrap_or(0);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self { cards, selected, focus, generation: 0 }
    }

    /// The selected template's id.
    pub fn selected(&self) -> &'static str {
        self.cards[self.selected].id
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.cards.len() && ix != self.selected {
            self.selected = ix;
            cx.notify();
        }
    }

    /// Use the selected template.
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        let card = &self.cards[self.selected];
        if let Some(flow) = template(card.id) {
            cx.emit(TemplatePickerEvent::Picked { template: card.id, flow });
        }
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(TemplatePickerEvent::Cancelled);
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import flow".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |_, cx| cx.emit(TemplatePickerEvent::Imported { path }));
            }
        })
        .detach();
    }

    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let count = self.cards.len();
        let ix = self.selected;
        match event.keystroke.key.as_str() {
            "enter" => self.confirm(cx),
            "escape" => self.cancel(cx),
            "left" => self.select(ix.saturating_sub(1), cx),
            "right" => self.select((ix + 1).min(count - 1), cx),
            "up" => self.select(ix.saturating_sub(COLUMNS), cx),
            "down" if ix + COLUMNS < count => self.select(ix + COLUMNS, cx),
            "tab" => self.select((ix + 1) % count, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_card(&self, ix: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let card = &self.cards[ix];
        let selected = ix == self.selected;
        let hover = t.border_strong.opacity(1.);
        let thumb = div()
            .flex_none()
            .w_full()
            .h(px(THUMB_HEIGHT))
            .rounded(px(THUMB_RADIUS))
            .bg(super::thumb::tile_color(t))
            .overflow_hidden()
            .children(card.graph.clone().map(|graph| thumbnail(graph, ThumbStyle::CARD, t)));
        v_flex()
            .id(("flow-template", ix))
            .flex_none()
            .w(px((WIDTH - 2. * PAD - GAP * (COLUMNS - 1) as f32) / COLUMNS as f32))
            .h(px(CARD_HEIGHT))
            .p(px(CARD_PAD))
            .rounded(px(CARD_RADIUS))
            .border_1()
            .cursor_pointer()
            .map(|this| {
                if selected {
                    this.border_color(t.accent).bg(t.accent_tint)
                } else {
                    this.border_color(t.border).bg(t.panel_bg).hover(move |style| style.border_color(hover))
                }
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.select(ix, cx);
                if event.click_count() >= 2 {
                    this.confirm(cx);
                }
            }))
            .child(thumb)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .px(px(4.))
                    .pt(px(14.))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(card.name))
                    .child(
                        div()
                            .mt(px(7.))
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(t.text_muted)
                            .child(card.blurb),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(if selected { t.accent } else { t.line_number })
                            .child(card.meta.clone()),
                    ),
            )
            .into_any_element()
    }
}

impl Render for TemplatePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let viewport = window.viewport_size();
        let cards: Vec<AnyElement> = (0..self.cards.len()).map(|ix| self.render_card(ix, &t, cx)).collect();
        let mut grid = v_flex().gap(px(GAP)).p(px(PAD));
        let mut cards = cards.into_iter();
        loop {
            let row: Vec<AnyElement> = cards.by_ref().take(COLUMNS).collect();
            if row.is_empty() {
                break;
            }
            grid = grid.child(h_flex().gap(px(GAP)).children(row));
        }
        let link = t.link;
        let hover = t.hover_bg;
        let accent_hover = t.accent.opacity(0.88);
        let panel = v_flex()
            .id("flow-templates")
            .occlude()
            .relative()
            .w(px(WIDTH))
            .max_h(viewport.height - px(48.))
            .rounded(px(RADIUS))
            .bg(Hsla { a: 1., ..t.sheet_bg })
            .border_1()
            .border_color(t.glass_border)
            .shadow(vec![t.sheet_shadow.clone()])
            .font_family(t.ui_font.clone())
            .cursor_default()
            .child(
                v_flex()
                    .px(px(PAD))
                    .pt(px(20.))
                    .pb(px(18.))
                    .gap(px(5.))
                    .border_b_1()
                    .border_color(t.border)
                    .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Start a flow"))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(t.text_muted)
                            .child("Pick a shape to start from. Every node stays editable."),
                    ),
            )
            .child(grid)
            .child(
                h_flex()
                    .px(px(PAD))
                    .py(px(18.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .id("flow-templates-import")
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(t.text_secondary)
                            .hover(move |style| style.text_color(link))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.import(cx)))
                            .child("Or import a flow file (.dove-flow)"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("flow-templates-cancel")
                            .px(px(18.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border_strong)
                            .text_size(px(13.))
                            .text_color(t.text)
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)))
                            .child("Cancel"),
                    )
                    .child(
                        h_flex()
                            .id("flow-templates-use")
                            .gap(px(7.))
                            .px(px(14.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .bg(t.accent)
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.on_primary)
                            .cursor_pointer()
                            .hover(move |style| style.bg(accent_hover))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx)))
                            .child("Use this template")
                            .child(Icon::new(IconName::CornerDownLeft).size(px(13.)).text_color(t.on_primary)),
                    ),
            );
        let fade = motion::duration(FADE_IN, cx);
        let panel = if fade.is_zero() {
            panel.into_any_element()
        } else {
            panel
                .with_animation(("flow-templates-in", self.generation), Animation::new(fade).with_easing(ease_out_quint()), |panel, delta| {
                    panel.top(px(RISE * (1. - delta))).opacity(delta)
                })
                .into_any_element()
        };
        let layer = div()
            .id("flow-templates-layer")
            .w(viewport.width)
            .h(viewport.height)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| this.key(event, cx)))
            .child(
                div()
                    .id("flow-templates-scrim")
                    .absolute()
                    .inset_0()
                    .bg(t.scrim)
                    .occlude()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| this.cancel(cx))),
            )
            .child(div().absolute().inset_0().flex().items_center().justify_center().child(panel));
        deferred(anchored().position(point(px(0.), px(0.))).child(layer)).with_priority(2)
    }
}
