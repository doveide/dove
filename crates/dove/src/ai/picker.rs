//! The model picker ("AI and models · providers and picking models":
//! Picking a model, Searching models, The Agents panel's model picker): a
//! search over every connected model, filters (Tools, Vision, Fast, Free),
//! then the starred models, the recent ones, and each provider (its count,
//! "6 shown of 312" for a gateway) to open its list. Searching matches
//! across providers, so the same model can be compared by price; models a
//! gateway hides show dimmed with "hidden", and models of providers not
//! connected yet come last with Connect. Every row has the context size, the
//! price per million input tokens, a check on the one in use and a star.
//!
//! Keys: ↑↓ move, Enter picks (or opens a provider), S stars (with an empty
//! search), ← or Esc leave a provider, Esc closes.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveUp},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{models, ui};
use crate::{
    settings::Settings,
    tasks::{self, ModelChoice},
    theme::{Tokens, tokens, with_alpha},
};

/// How many recent models show.
const RECENT: usize = 3;
/// How many models of providers not connected a search lists.
const UNCONNECTED: usize = 5;

#[derive(Clone, Debug)]
pub enum ModelPickerEvent {
    /// A model was picked (`provider/id`).
    Picked(Arc<str>),
    /// The effort row was set (`low`, `medium`, `high`).
    Effort(Arc<str>),
    /// Add a provider (the footer's link).
    AddProvider,
    /// Connect the provider of a model not connected yet.
    Connect(Arc<str>),
    Dismissed,
}

/// The filters under the search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    pub tools: bool,
    pub vision: bool,
    pub fast: bool,
    pub free: bool,
}

const FILTERS: [(&str, fn(&mut Filters) -> &mut bool); 4] = [
    ("Tools", |f| &mut f.tools),
    ("Vision", |f| &mut f.vision),
    ("Fast", |f| &mut f.fast),
    ("Free", |f| &mut f.free),
];

/// One line of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Section(SharedString),
    Model { choice: ModelChoice, starred: bool, hidden: bool, connected: bool },
    /// A provider to open: its id, name and how many models it shows.
    Provider { provider: Arc<str>, name: SharedString, count: SharedString },
}

impl Line {
    fn selectable(&self) -> bool {
        !matches!(self, Line::Section(_))
    }
}

/// What the list shows, from the models.
pub struct Inputs<'a> {
    /// Connected models, with whether each is shown in pickers.
    pub models: &'a [(ModelChoice, bool)],
    pub unconnected: &'a [ModelChoice],
    pub starred: &'a [String],
    pub recent: &'a [String],
    pub query: &'a str,
    pub filters: Filters,
    /// The provider opened from All models.
    pub provider: Option<&'a str>,
    /// The Agents panel's compact list: no "All models" while starred or
    /// recent models fill it (search finds the rest).
    pub compact: bool,
}

/// Whether `choice` is fast: a small model of its family, or a provider
/// known for speed.
pub fn is_fast(choice: &ModelChoice) -> bool {
    let name = choice.name.to_lowercase();
    ["flash", "haiku", "mini", "nano", "lite", "instant", "small", "turbo", "fast"].iter().any(|word| name.contains(word))
        || matches!(&*choice.provider, "groq" | "cerebras" | "sambanova")
}

/// Whether `choice` costs nothing.
pub fn is_free(choice: &ModelChoice) -> bool {
    choice.price.is_none_or(|price| price <= 0.)
}

fn passes(choice: &ModelChoice, filters: Filters) -> bool {
    // Every model dove lists can call tools: its catalog keeps only those.
    (!filters.vision || choice.images) && (!filters.fast || is_fast(choice)) && (!filters.free || is_free(choice))
}

fn matches(choice: &ModelChoice, query: &str) -> bool {
    let haystack = format!("{} {} {} {}", choice.name, choice.id, choice.group, choice.provider).to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(&word.to_lowercase()))
}

/// The list's lines.
pub fn lines(input: &Inputs) -> Vec<Line> {
    let mut out = Vec::new();
    let starred_of = |choice: &ModelChoice| input.starred.iter().any(|id| **id == *choice.id);
    let model = |choice: &ModelChoice, hidden: bool, connected: bool| Line::Model {
        choice: choice.clone(),
        starred: starred_of(choice),
        hidden,
        connected,
    };
    let query = input.query.trim();
    if let Some(provider) = input.provider {
        let mut models: Vec<&(ModelChoice, bool)> =
            input.models.iter().filter(|(choice, _)| *choice.provider == *provider && passes(choice, input.filters)).collect();
        models.retain(|(choice, _)| query.is_empty() || matches(choice, query));
        if let Some((first, _)) = models.first() {
            out.push(Line::Section(first.group.to_uppercase().into()));
        }
        out.extend(models.into_iter().map(|(choice, shown)| model(choice, !shown, true)));
        return out;
    }
    if query.is_empty() {
        let shown = |id: &str| input.models.iter().find(|(choice, shown)| *shown && *choice.id == *id && passes(choice, input.filters));
        let starred: Vec<&ModelChoice> = input.starred.iter().filter_map(|id| shown(id)).map(|(choice, _)| choice).collect();
        if !starred.is_empty() {
            out.push(Line::Section("STARRED".into()));
            out.extend(starred.iter().map(|choice| model(choice, false, true)));
        }
        let recent: Vec<&ModelChoice> = input
            .recent
            .iter()
            .filter(|id| !input.starred.contains(id))
            .filter_map(|id| shown(id))
            .map(|(choice, _)| choice)
            .take(RECENT)
            .collect();
        if !recent.is_empty() {
            out.push(Line::Section("RECENT".into()));
            out.extend(recent.iter().map(|choice| model(choice, false, true)));
        }
        let mut providers: Vec<(Arc<str>, SharedString, usize, usize)> = Vec::new();
        for (choice, shown) in input.models {
            match providers.iter_mut().find(|(provider, ..)| *provider == choice.provider) {
                Some(entry) => {
                    entry.2 += usize::from(*shown);
                    entry.3 += 1;
                }
                None => providers.push((choice.provider.clone(), choice.group.clone(), usize::from(*shown), 1)),
            }
        }
        if !providers.is_empty() && !(input.compact && !out.is_empty()) {
            out.push(Line::Section("ALL MODELS".into()));
            out.extend(providers.into_iter().map(|(provider, name, shown, all)| Line::Provider {
                provider,
                name,
                count: if shown == all { all.to_string().into() } else { format!("{shown} shown of {all}").into() },
            }));
        }
        return out;
    }
    let found: Vec<&(ModelChoice, bool)> =
        input.models.iter().filter(|(choice, _)| matches(choice, query) && passes(choice, input.filters)).collect();
    let starred: Vec<&&(ModelChoice, bool)> = found.iter().filter(|(choice, _)| starred_of(choice)).collect();
    if !starred.is_empty() {
        out.push(Line::Section("STARRED".into()));
        out.extend(starred.iter().map(|(choice, shown)| model(choice, !shown, true)));
    }
    let mut groups: Vec<SharedString> = Vec::new();
    for (choice, _) in found.iter().filter(|(choice, _)| !starred_of(choice)) {
        if !groups.contains(&choice.group) {
            groups.push(choice.group.clone());
        }
    }
    for group in groups {
        out.push(Line::Section(group.to_uppercase().into()));
        // Shown models first, the hidden ones after them.
        let mut rows: Vec<&&(ModelChoice, bool)> =
            found.iter().filter(|(choice, _)| choice.group == group && !starred_of(choice)).collect();
        rows.sort_by_key(|(_, shown)| !shown);
        out.extend(rows.into_iter().map(|(choice, shown)| model(choice, !shown, true)));
    }
    let later: Vec<&ModelChoice> =
        input.unconnected.iter().filter(|choice| matches(choice, query) && passes(choice, input.filters)).take(UNCONNECTED).collect();
    if !later.is_empty() {
        out.push(Line::Section("NOT CONNECTED YET".into()));
        out.extend(later.into_iter().map(|choice| model(choice, false, false)));
    }
    out
}

pub struct ModelPicker {
    current: Option<Arc<str>>,
    /// The effort row's level; `None`: no row. Only the Agents panel's
    /// picker has the row, and it is the compact one (330 px, no filters,
    /// no context column).
    effort: Option<Arc<str>>,
    /// The recently picked models, as of opening.
    recent: Vec<String>,
    search: Entity<InputState>,
    filters: Filters,
    provider: Option<Arc<str>>,
    selected: Option<usize>,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl EventEmitter<ModelPickerEvent> for ModelPicker {}

impl Focusable for ModelPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        Focusable::focus_handle(self.search.read(cx), cx)
    }
}

impl ModelPicker {
    /// `current`: the model in use (checked); `effort`: show the effort row
    /// at this level.
    pub fn new(current: Option<Arc<str>>, effort: Option<Arc<str>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let total = models::picker_models(cx).len();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(format!("Search {total} models")));
        search.update(cx, |search, cx| search.focus(window, cx));
        let subscription = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
            if let InputEvent::Change = event {
                this.selected = None;
                cx.notify();
            }
        });
        Self {
            current,
            effort,
            recent: Settings::load().recent_models,
            search,
            filters: Filters::default(),
            provider: None,
            selected: None,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().to_string()
    }

    fn lines(&self, cx: &App) -> Vec<Line> {
        let models = models::picker_models(cx);
        let unconnected = tasks::unconnected_models(cx);
        let starred = super::starred(cx);
        let recent = &self.recent;
        let query = self.query(cx);
        lines(&Inputs {
            models: &models,
            unconnected: &unconnected,
            starred: &starred,
            recent,
            query: &query,
            filters: self.filters,
            provider: self.provider.as_deref(),
            compact: self.effort.is_some(),
        })
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let lines = self.lines(cx);
        let selectable: Vec<usize> = lines.iter().enumerate().filter(|(_, line)| line.selectable()).map(|(ix, _)| ix).collect();
        if selectable.is_empty() {
            return;
        }
        let at = self.selected.and_then(|selected| selectable.iter().position(|ix| *ix == selected));
        let next = match (at, down) {
            (None, true) => 0,
            (None, false) => selectable.len() - 1,
            (Some(at), true) => (at + 1).min(selectable.len() - 1),
            (Some(at), false) => at.saturating_sub(1),
        };
        self.selected = Some(selectable[next]);
        self.scroll.scroll_to_item(selectable[next]);
        cx.notify();
    }

    fn activate(&mut self, line: &Line, window: &mut Window, cx: &mut Context<Self>) {
        match line {
            Line::Section(_) => {}
            Line::Provider { provider, .. } => {
                self.provider = Some(provider.clone());
                self.selected = None;
                self.search.update(cx, |search, cx| search.set_value("", window, cx));
                cx.notify();
            }
            Line::Model { choice, connected: false, .. } => cx.emit(ModelPickerEvent::Connect(choice.provider.clone())),
            Line::Model { choice, .. } => {
                models::note_recent(&choice.id);
                cx.emit(ModelPickerEvent::Picked(choice.id.clone()));
            }
        }
    }

    fn move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.step(false, cx);
    }

    fn move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.step(true, cx);
    }

    fn back(&mut self, _: &MoveLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.provider.is_some() && self.query(cx).is_empty() {
            cx.stop_propagation();
            self.leave_provider(window, cx);
        }
    }

    fn leave_provider(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.provider = None;
        self.selected = None;
        cx.notify();
    }

    fn confirm(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let lines = self.lines(cx);
        let line = match self.selected {
            Some(ix) => lines.get(ix).cloned(),
            None => lines.into_iter().find(Line::selectable),
        };
        if let Some(line) = line {
            self.activate(&line, window, cx);
        }
    }

    fn dismiss(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.provider.is_some() {
            self.leave_provider(window, cx);
        } else {
            cx.emit(ModelPickerEvent::Dismissed);
        }
    }

    /// S stars the selected model while nothing is typed.
    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.key != "s" || keystroke.modifiers.modified() || !self.query(cx).is_empty() {
            return;
        }
        let lines = self.lines(cx);
        if let Some(Line::Model { choice, connected: true, .. }) = self.selected.and_then(|ix| lines.get(ix)) {
            cx.stop_propagation();
            super::toggle_star(&choice.id, cx);
            cx.notify();
        }
    }

    fn render_line(&self, ix: usize, line: &Line, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected == Some(ix);
        match line {
            Line::Section(title) => div()
                .flex()
                .items_center()
                .w_full()
                .pt(px(8.))
                .pb(px(3.))
                .px(px(9.))
                .text_size(px(10.5))
                .line_height(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_muted)
                .child(title.clone())
                .into_any_element(),
            Line::Provider { provider, name, count } => {
                let line = line.clone();
                row_box(ix, selected, t)
                    .child(ui::brand(provider, t))
                    .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(name.clone()))
                    .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(count.clone()))
                    .child(div().flex_1())
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
                    .on_click(cx.listener(move |this, _, window, cx| this.activate(&line, window, cx)))
                    .into_any_element()
            }
            Line::Model { choice, starred, hidden, connected } => {
                let current = self.current.as_deref() == Some(&*choice.id);
                let line = line.clone();
                let id = choice.id.clone();
                // The compact list (330 px) has no room for the "very fast"
                // tag, nor for a fixed price column.
                let compact = self.effort.is_some();
                let tag = if *hidden {
                    Some(tag("hidden", t.text_muted, t.veil(0x14)))
                } else if !connected && !compact && is_fast(choice) {
                    Some(tag("very fast", t.green, with_alpha(t.green, 0x1f)))
                } else {
                    None
                };
                row_box(ix, selected, t)
                    .when(*hidden, |this| this.opacity(0.5))
                    .child(ui::brand(&choice.provider, t))
                    // A long name gives way (ellipsis) past 160 px, the
                    // provider after it first: the price and Connect stay.
                    .child(div().flex_shrink_0().max_w(px(160.)).truncate().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(choice.name.clone()))
                    // A model not connected yet always says through which
                    // provider, by its full name: its twin may be connected
                    // through another of the same maker (Claude Pro/Max in,
                    // the Anthropic API not).
                    .when(!connected || ui::shows_provider(choice), |this| {
                        let group = if *connected {
                            choice.group.clone()
                        } else {
                            dove_llm::catalog::spec::providers()
                                .get(&choice.provider)
                                .map_or_else(|| choice.group.clone(), |spec| SharedString::from(spec.name.clone()))
                        };
                        this.child(div().min_w_0().truncate().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(group))
                    })
                    .children(tag)
                    .child(div().flex_1())
                    .when(!compact, |this| {
                        this.child(div().flex_none().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(ui::context_label(choice.context)))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .justify_end()
                            .when(!compact, |this| this.w(px(62.)))
                            .text_size(px(11.5))
                            .line_height(px(14.))
                            .text_color(if is_free(choice) { t.green } else { t.text_muted })
                            .child(ui::price_label(choice.price)),
                    )
                    // One not connected can't be the model in use.
                    .when(*connected, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .w(px(14.))
                                .when(current, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(t.blue))),
                        )
                    })
                    .when(*connected, |this| {
                        this.child(
                            div()
                                .id(SharedString::from(format!("star-{id}")))
                                .flex_none()
                                .cursor_pointer()
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    super::toggle_star(&id, cx);
                                    cx.notify();
                                }))
                                .child(ui::star(*starred, 14., t)),
                        )
                    })
                    .when(!connected, |this| {
                        this.child(div().flex_none().text_size(px(11.5)).line_height(px(14.)).text_color(t.blue).child("Connect"))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.activate(&line, window, cx)))
                    .into_any_element()
            }
        }
    }
}

fn row_box(ix: usize, selected: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(ix)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .w_full()
        .h(px(30.))
        .pl(px(9.))
        .pr(px(8.))
        .rounded(px(6.))
        .cursor_pointer()
        .when(selected, |this| this.bg(with_alpha(t.blue, 0x38)))
        .when(!selected, |this| this.hover(|this| this.bg(t.veil(0x0f))))
}

fn tag(text: &'static str, color: Hsla, bg: Hsla) -> Div {
    div().flex_none().px(px(5.)).rounded(px(4.)).bg(bg).text_size(px(10.5)).line_height(px(13.)).text_color(color).child(text)
}

impl Render for ModelPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let lines = self.lines(cx);
        let query = self.query(cx);
        let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let results = lines.iter().filter(|line| matches!(line, Line::Model { .. })).count();
        let search = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(7.))
            .w_full()
            .h(px(30.))
            .px(px(9.))
            .rounded(px(7.))
            .bg(t.veil(0x0f))
            .border_1()
            .border_color(if focused && !query.is_empty() { t.blue } else { t.veil(0x14) })
            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
                        .appearance(false)
                        .px_0()
                        .py_0()
                        .text_size(px(12.5)),
                ),
            )
            .when(!query.trim().is_empty(), |this| {
                this.child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(format!("{results} results")))
            });
        let filters = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .w_full()
            .pt(px(6.))
            .pb(px(2.))
            .px(px(4.))
            .child(div().flex().items_center().gap(px(5.)).children(FILTERS.iter().enumerate().map(|(ix, (label, field))| {
                let mut filters = self.filters;
                let on = *field(&mut filters);
                div()
                    .id(ix)
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .bg(if on { with_alpha(t.blue, 0x38) } else { t.veil(0x0f) })
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .line_height(px(14.))
                    .text_color(if on { t.text } else { t.text_secondary })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let flag = field(&mut this.filters);
                        *flag = !*flag;
                        this.selected = None;
                        cx.notify();
                    }))
                    .child(*label)
            })))
            .child(div().flex_1())
            .child(div().text_size(px(11.)).line_height(px(13.)).text_color(t.text_faint).child("context · price per 1M"));
        let back = self.provider.is_some().then(|| {
            div()
                .id("back")
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(9.))
                .pt(px(6.))
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .hover(|this| this.text_color(t.text))
                .on_click(cx.listener(|this, _, window, cx| this.leave_provider(window, cx)))
                .child(Icon::new(IconName::ChevronLeft).size(px(12.)))
                .child("All models")
        });
        let rows: Vec<AnyElement> = lines.iter().enumerate().map(|(ix, line)| self.render_line(ix, line, &t, cx)).collect();
        let empty = rows.is_empty().then(|| {
            div().px(px(9.)).py(px(10.)).text_size(px(12.)).text_color(t.text_muted).child(if query.trim().is_empty() {
                "No model is connected yet. Add a provider to pick one."
            } else {
                "No model matches."
            })
        });
        let effort = self.effort.clone().map(|level| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .px(px(9.))
                .pt(px(8.))
                .pb(px(4.))
                .border_t_1()
                .border_color(t.veil(0x12))
                .child(div().flex_1().text_size(px(12.5)).text_color(t.text).child("Effort"))
                .child(div().flex().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.veil(0x0f)).children(["low", "medium", "high"].into_iter().map(|option| {
                    let on = &*level == option;
                    div()
                        .id(option)
                        .px(px(10.))
                        .py(px(2.))
                        .rounded(px(5.))
                        .when(on, |this| this.bg(t.veil(0x24)))
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(if on { t.text } else { t.text_secondary })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.effort = Some(option.into());
                            cx.emit(ModelPickerEvent::Effort(option.into()));
                            cx.notify();
                        }))
                        .child(ui::capitalized(option))
                })))
        });
        div()
            .id("model-picker")
            .flex()
            .flex_col()
            .gap(px(1.))
            .w(px(if self.effort.is_some() { 330. } else { 440. }))
            .p(px(6.))
            .rounded(px(12.))
            .border_1()
            .border_color(t.veil(0x1f))
            .bg(t.raised_bg)
            .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
            .occlude()
            .capture_action(cx.listener(Self::move_up))
            .capture_action(cx.listener(Self::move_down))
            .capture_action(cx.listener(Self::back))
            .capture_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(Self::dismiss))
            .capture_key_down(cx.listener(Self::key_down))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(ModelPickerEvent::Dismissed)))
            .child(search)
            .when(self.effort.is_none(), |this| this.child(filters))
            .children(back)
            .child(
                div()
                    .id("model-picker-rows")
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .w_full()
                    .max_h(px(330.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows)
                    .children(empty),
            )
            .children(effort)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .w_full()
                    .pt(px(6.))
                    .pb(px(3.))
                    .px(px(9.))
                    .border_t_1()
                    .border_color(t.veil(0x12))
                    .child(
                        div()
                            .id("add-provider")
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .text_color(t.blue)
                            .cursor_pointer()
                            .hover(|this| this.underline())
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ModelPickerEvent::AddProvider)))
                            .child("Add a provider"),
                    )
                    .child(div().flex_1())
                    .child(div().text_size(px(11.)).line_height(px(13.)).text_color(t.text_faint).child("↑↓ move · Enter pick · S star")),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    fn choice(provider: &str, id: &str, name: &str, group: &str, price: Option<f64>) -> ModelChoice {
        ModelChoice {
            id: format!("{provider}/{id}").into(),
            name: name.to_string().into(),
            provider: provider.into(),
            note: Default::default(),
            group: group.to_string().into(),
            price,
            context: 128_000,
            images: false,
        }
    }

    fn names(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| match line {
                Line::Section(title) => format!("# {title}"),
                Line::Model { choice, hidden: true, .. } => format!("{} (hidden)", choice.name),
                Line::Model { choice, connected: false, .. } => format!("{} (connect)", choice.name),
                Line::Model { choice, .. } => choice.name.to_string(),
                Line::Provider { name, count, .. } => format!("{name} {count}"),
            })
            .collect()
    }

    #[test]
    fn starred_and_recent_come_first_then_each_provider() {
        let models = vec![
            (choice("anthropic", "opus", "Opus 5.5", "Anthropic", Some(15.)), true),
            (choice("anthropic", "sonnet", "Sonnet 5", "Anthropic", Some(3.)), true),
            (choice("openrouter", "gpt-5", "GPT-5", "OpenRouter", Some(10.)), true),
            (choice("openrouter", "llama", "Llama 3.1 405B", "OpenRouter", Some(0.8)), false),
            (choice("ollama", "llama3.3", "llama 3.3 70B", "Ollama", None), true),
        ];
        let starred = vec!["anthropic/opus".to_owned(), "ollama/llama3.3".to_owned()];
        let recent = vec!["anthropic/opus".to_owned(), "openrouter/gpt-5".to_owned()];
        let base = Inputs { models: &models, unconnected: &[], starred: &starred, recent: &recent, query: "", filters: Filters::default(), provider: None, compact: false };
        assert_eq!(
            names(&lines(&base)),
            ["# STARRED", "Opus 5.5", "llama 3.3 70B", "# RECENT", "GPT-5", "# ALL MODELS", "Anthropic 2", "OpenRouter 1 shown of 2", "Ollama 1"]
        );
        let compact = Inputs { compact: true, ..base };
        assert_eq!(names(&lines(&compact)), ["# STARRED", "Opus 5.5", "llama 3.3 70B", "# RECENT", "GPT-5"], "the compact list leaves the rest to search");
        let nothing_starred = Inputs { compact: true, starred: &[], recent: &[], ..base };
        assert_eq!(names(&lines(&nothing_starred))[0], "# ALL MODELS", "with nothing starred or recent it lists every provider");
        let free = Inputs { filters: Filters { free: true, ..Filters::default() }, ..base };
        assert_eq!(names(&lines(&free))[..2], ["# STARRED", "llama 3.3 70B"], "filters apply to every row");
        let opened = Inputs { provider: Some("openrouter"), ..base };
        assert_eq!(names(&lines(&opened)), ["# OPENROUTER", "GPT-5", "Llama 3.1 405B (hidden)"]);
    }

    #[test]
    fn a_search_compares_providers_and_offers_ones_not_connected() {
        let models = vec![
            (choice("openrouter", "llama-4", "Llama 4 Maverick", "OpenRouter", Some(0.2)), true),
            (choice("openrouter", "llama-31", "Llama 3.1 405B", "OpenRouter", Some(0.8)), false),
            (choice("ollama", "llama3.3", "llama 3.3 70B", "Ollama", None), true),
        ];
        let unconnected = vec![choice("groq", "llama-3.3-70b", "Llama 3.3 70B", "Groq", Some(0.59))];
        let starred = vec!["ollama/llama3.3".to_owned()];
        let input = Inputs { models: &models, unconnected: &unconnected, starred: &starred, recent: &[], query: "llama", filters: Filters::default(), provider: None, compact: false };
        assert_eq!(
            names(&lines(&input)),
            ["# STARRED", "llama 3.3 70B", "# OPENROUTER", "Llama 4 Maverick", "Llama 3.1 405B (hidden)", "# NOT CONNECTED YET", "Llama 3.3 70B (connect)"]
        );
        assert!(is_fast(&unconnected[0]), "Groq is fast");
        assert!(is_free(&models[2].0));
    }
}
