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
//! It is dove's only model picker: every place that chooses a model opens it
//! at its control with a [`Request`] (the model in use there, the filters it
//! starts with, the Agents panel's effort row, what a pick applies to) and
//! the window draws it once, over everything ([`overlay`]). Only Add a
//! provider draws it inside itself, on the models of the provider just added
//! ([`ModelPicker::of_provider`]).
//!
//! Keys: ↑↓ move, Enter picks (or opens a provider), S stars (with an empty
//! search), Tab changes what a pick applies to, ← or Esc leave a provider,
//! Esc closes.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveUp},
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use dove_llm::Effort;

use super::{
    dialog::{self, Dialog},
    models, ui,
};
use crate::{
    chrome::flight_bar::bounds_probe,
    tasks::{self, ModelChoice},
    theme::{Tokens, tokens, with_alpha},
};

/// How many recent models show.
const RECENT: usize = 3;
/// How many models of providers not connected a search lists.
const UNCONNECTED: usize = 5;

/// The efforts the row offers, lowest first: the word the settings and the
/// session use, and its label.
const EFFORTS: [(Effort, &str, &str); 5] = [
    (Effort::Low, "low", "Low"),
    (Effort::Medium, "medium", "Medium"),
    (Effort::High, "high", "High"),
    (Effort::XHigh, "xhigh", "Extra high"),
    (Effort::Max, "max", "Max"),
];

/// The effort row for a model that accepts `accepted` (empty: not known, so
/// the three levels every provider has), as word, label and whether it is
/// the one in use. A `level` the model doesn't have runs as the next lower
/// one, as the agent runs it.
fn effort_row(accepted: &[Effort], level: &str) -> Vec<(&'static str, &'static str, bool)> {
    let mut offered: Vec<_> = EFFORTS.into_iter().filter(|(effort, ..)| accepted.contains(effort)).collect();
    if offered.is_empty() {
        offered.extend(EFFORTS.into_iter().take(3));
    }
    let wanted = EFFORTS.iter().find(|(_, word, _)| *word == level).map(|(effort, ..)| *effort);
    let used = wanted.map(|wanted| offered.iter().rposition(|(effort, ..)| *effort <= wanted).unwrap_or(0));
    offered.into_iter().enumerate().map(|(ix, (_, word, label))| (word, label, used == Some(ix))).collect()
}

#[derive(Clone, Debug)]
pub enum ModelPickerEvent {
    /// A model was picked (`provider/id`).
    Picked(Arc<str>),
    /// The effort row was set (a word of [`EFFORTS`]).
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

const FILTERS: [(&str, fn(&mut Filters) -> &mut bool); 4] =
    [("Tools", |f| &mut f.tools), ("Vision", |f| &mut f.vision), ("Fast", |f| &mut f.fast), ("Free", |f| &mut f.free)];

/// One line of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Section(SharedString),
    Model {
        choice: ModelChoice,
        starred: bool,
        hidden: bool,
        connected: bool,
    },
    /// A provider to open: its id, name and how many models it shows.
    Provider {
        provider: Arc<str>,
        name: SharedString,
        count: SharedString,
    },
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

/// Collapse punctuation and whitespace runs into single spaces so queries like
/// `"qwen 3 8"`, `"qwen-3-8"` and `"qwen 3.8"` match the same models.
fn fold_separators(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = true;
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            out.push(ch);
            space = false;
        } else if !space {
            out.push(' ');
            space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn matches(choice: &ModelChoice, query: &str) -> bool {
    let haystack = format!("{} {} {} {}", choice.name, choice.id, choice.group, choice.provider).to_lowercase();
    let folded = fold_separators(&haystack);
    query.split_whitespace().all(|word| {
        let lower = word.to_lowercase();
        if haystack.contains(&lower) {
            return true;
        }
        let folded_word = fold_separators(&lower);
        !folded_word.is_empty() && folded.contains(&folded_word)
    })
}

/// Model slug shown below a row's title when multiple visible rows share the
/// same leading name prefix (e.g. five Venice DeepSeek V4.1 Flash variants) or
/// the display name is long enough to truncate in the compact picker.
fn model_subtitles(lines: &[Line]) -> Vec<Option<SharedString>> {
    const PREFIX_CHARS: usize = 18;
    const LONG_NAME_CHARS: usize = 24;

    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for line in lines {
        if let Line::Model { choice, .. } = line {
            let key: String = choice.name.to_lowercase().chars().take(PREFIX_CHARS).collect();
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    lines
        .iter()
        .map(|line| match line {
            Line::Model { choice, .. } => {
                let key: String = choice.name.to_lowercase().chars().take(PREFIX_CHARS).collect();
                let collides = counts.get(&key).copied().unwrap_or(0) > 1;
                let long = choice.name.chars().count() > LONG_NAME_CHARS;
                if collides || long {
                    let slug = choice.id.split_once('/').map_or(&*choice.id, |(_, slug)| slug);
                    Some(SharedString::from(slug.to_owned()))
                } else {
                    None
                }
            }
            _ => None,
        })
        .collect()
}

/// Whether each line sits inside a single-provider section (not STARRED,
/// RECENT, ALL MODELS, or NOT CONNECTED YET), where repeating the provider
/// name on every row would be redundant.
fn in_provider_sections(lines: &[Line]) -> Vec<bool> {
    let mut grouped = false;
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        if let Line::Section(title) = line {
            grouped = !matches!(&**title, "STARRED" | "RECENT" | "ALL MODELS" | "NOT CONNECTED YET");
        }
        out.push(grouped);
    }
    out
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
    /// What a pick applies to ("Just this run", "Save to the flow"), with
    /// the row's label; empty: no row.
    scopes: Option<(SharedString, Vec<SharedString>)>,
    scope: usize,
    /// The recently picked models, as of opening (the one in use first).
    recent: Vec<String>,
    search: Entity<InputState>,
    filters: Filters,
    provider: Option<Arc<str>>,
    /// Part of a dialog that chose the provider: no card around it, no way
    /// to the other providers.
    embedded: bool,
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
    fn new(request: &Request, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let total = models::picker_models(cx).len();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(format!("Search {total} models")));
        search.update(cx, |search, cx| search.focus(window, cx));
        let subscription = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
            if let InputEvent::Change = event {
                this.selected = None;
                cx.notify();
            }
        });
        let mut recent = crate::settings::state::read(|stored| stored.recent_models.clone());
        if let Some(current) = &request.current {
            recent.retain(|id| **id != **current);
            recent.insert(0, current.to_string());
        }
        Self {
            current: request.current.clone(),
            effort: request.effort.as_ref().map(|(level, _)| level.clone()),
            scopes: request.scopes.clone(),
            scope: 0,
            recent,
            search,
            filters: request.filters,
            provider: None,
            embedded: false,
            selected: None,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    /// The picker as part of a dialog, on `provider`'s models only, for the
    /// model chats and new tasks run on. Its search takes the focus: make it
    /// outside of drawing a frame (see [`dialog::open`]).
    pub(super) fn of_provider(provider: Arc<str>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(&Request::new("provider-dialog", tasks::default_model(cx)).tools(), window, cx);
        let count = models::picker_models(cx).iter().filter(|(choice, _)| choice.provider == provider).count();
        this.search.update(cx, |search, cx| search.set_placeholder(format!("Search {count} models"), window, cx));
        this.provider = Some(provider);
        this.embedded = true;
        this
    }

    /// Which of the scopes a pick applies to (0 without scopes).
    pub fn scope(&self) -> usize {
        self.scope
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
                models::note_recent(self.current.as_deref(), &choice.id);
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
        if self.provider.is_some() && !self.embedded && self.query(cx).is_empty() {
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
        if self.provider.is_some() && !self.embedded {
            self.leave_provider(window, cx);
        } else {
            cx.emit(ModelPickerEvent::Dismissed);
        }
    }

    /// S stars the selected model while nothing is typed; Tab changes what
    /// a pick applies to.
    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.key == "tab" && !keystroke.modifiers.control && !keystroke.modifiers.alt {
            if let Some((_, scopes)) = &self.scopes {
                cx.stop_propagation();
                let count = scopes.len();
                self.scope = if keystroke.modifiers.shift { (self.scope + count - 1) % count } else { (self.scope + 1) % count };
                cx.notify();
            }
            return;
        }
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

    fn render_line(
        &self,
        ix: usize,
        line: &Line,
        subtitle: Option<SharedString>,
        in_provider_section: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
                row_box(ix, selected, false, format!("{name}, {count} models"), t)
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
                    Some(tag("hidden", t.text_muted, t.border_subtle))
                } else if !connected && !compact && is_fast(choice) {
                    Some(tag("very fast", t.green, with_alpha(t.green, 0x1f)))
                } else {
                    None
                };
                let show_provider = !connected || (!in_provider_section && ui::shows_provider(choice));
                let has_subtitle = subtitle.is_some();
                let label = match (*connected, current) {
                    (false, _) => format!("{}, {}: connect", choice.name, choice.group),
                    (true, true) => format!("{}, {}, in use", choice.name, choice.group),
                    (true, false) => format!("{}, {}", choice.name, choice.group),
                };
                let tooltip_text = has_subtitle.then(|| format!("{} ({})", choice.name, choice.id));
                let primary = div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .w_full()
                    .child(
                        div()
                            .when(show_provider, |this| this.flex_shrink_0().max_w(px(160.)))
                            .when(!show_provider, |this| this.min_w_0())
                            .truncate()
                            .text_size(px(12.5))
                            .line_height(px(15.))
                            .text_color(t.text)
                            .child(choice.name.clone()),
                    )
                    // A model not connected yet always says through which
                    // provider, by its full name: its twin may be connected
                    // through another of the same maker (Claude Pro/Max in,
                    // the Anthropic API not).
                    .when(show_provider, |this| {
                        let group = if *connected {
                            choice.group.clone()
                        } else {
                            dove_llm::catalog::spec::providers()
                                .get(&choice.provider)
                                .map_or_else(|| choice.group.clone(), |spec| SharedString::from(spec.name.clone()))
                        };
                        this.child(
                            div().min_w_0().truncate().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(group),
                        )
                    })
                    .children(tag);
                row_box(ix, selected, has_subtitle, label, t)
                    .when(*hidden, |this| this.opacity(0.5))
                    .when_some(tooltip_text, |this, text| {
                        this.managed_tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
                    })
                    .child(ui::brand(&choice.provider, t))
                    .child(div().flex_1().min_w_0().flex().flex_col().gap(px(1.)).child(primary).when_some(subtitle, |this, slug| {
                        this.child(div().w_full().truncate().text_size(px(10.5)).line_height(px(13.)).text_color(t.text_muted).child(slug))
                    }))
                    .when(!compact, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_size(px(11.5))
                                .line_height(px(14.))
                                .text_color(t.text_muted)
                                .child(ui::context_label(choice.context)),
                        )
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
                                .role(accesskit::Role::Button)
                                .aria_label(if *starred { "Unstar" } else { "Star" })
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

fn row_box(ix: usize, selected: bool, tall: bool, label: String, t: &Tokens) -> Stateful<Div> {
    div()
        .id(("model-picker-row", ix))
        .role(accesskit::Role::ListBoxOption)
        .aria_label(label)
        .aria_selected(selected)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .w_full()
        .when(tall, |this| this.min_h(px(38.)).py(px(4.)))
        .when(!tall, |this| this.h(px(30.)))
        .pl(px(9.))
        .pr(px(8.))
        .rounded(px(6.))
        .cursor_pointer()
        .when(selected, |this| this.bg(with_alpha(t.blue, 0x38)))
        .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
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
            .bg(t.surface_subtle)
            .border_1()
            .border_color(if focused && !query.is_empty() { t.blue } else { t.border_subtle })
            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
            .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5))))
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
                    .id(("model-picker-filter", ix))
                    .role(accesskit::Role::CheckBox)
                    .aria_label(*label)
                    .aria_selected(on)
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .bg(if on { with_alpha(t.blue, 0x38) } else { t.surface_subtle })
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
        let back = (self.provider.is_some() && !self.embedded).then(|| {
            div()
                .id("model-picker-back")
                .role(accesskit::Role::Button)
                .aria_label("All models")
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
        let subtitles = model_subtitles(&lines);
        let grouped = in_provider_sections(&lines);
        let rows: Vec<AnyElement> =
            lines.iter().enumerate().map(|(ix, line)| self.render_line(ix, line, subtitles[ix].clone(), grouped[ix], &t, cx)).collect();
        let empty = rows.is_empty().then(|| {
            div().px(px(9.)).py(px(10.)).text_size(px(12.)).text_color(t.text_muted).child(if query.trim().is_empty() && !self.embedded {
                "No model is connected yet. Add a provider to pick one."
            } else {
                "No model matches."
            })
        });
        let effort = self.effort.clone().map(|level| {
            let accepted = self.current.as_deref().and_then(|current| {
                models::picker_models(cx).into_iter().find(|(choice, _)| *choice.id == *current).map(|(choice, _)| choice.efforts)
            });
            let row = effort_row(&accepted.unwrap_or_default(), &level);
            // All five fit the compact picker only closer together.
            let pad = px(if row.len() > 3 { 6. } else { 10. });
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .px(px(9.))
                .pt(px(8.))
                .pb(px(4.))
                .border_t_1()
                .border_color(t.border_subtle)
                .child(div().flex_1().text_size(px(12.5)).text_color(t.text).child("Effort"))
                .child(div().flex().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.surface_subtle).children(row.into_iter().map(
                    |(option, label, on)| {
                        div()
                            .id(SharedString::from(format!("model-picker-effort-{option}")))
                            .role(accesskit::Role::RadioButton)
                            .aria_label(label)
                            .aria_selected(on)
                            .px(pad)
                            .whitespace_nowrap()
                            .py(px(2.))
                            .rounded(px(5.))
                            .when(on, |this| this.bg(t.surface_active))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(if on { t.text } else { t.text_secondary })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.effort = Some(option.into());
                                cx.emit(ModelPickerEvent::Effort(option.into()));
                                cx.notify();
                            }))
                            .child(label)
                    },
                )))
        });
        let scope = self.scopes.clone().map(|(label, options)| {
            let chosen = self.scope;
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .px(px(9.))
                .pt(px(8.))
                .pb(px(4.))
                .border_t_1()
                .border_color(t.border_subtle)
                .child(div().flex_1().text_size(px(12.5)).text_color(t.text).child(label))
                .child(div().flex().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.surface_subtle).children(
                    options.into_iter().enumerate().map(|(ix, option)| {
                        let on = ix == chosen;
                        div()
                            .id(("model-picker-scope", ix))
                            .role(accesskit::Role::RadioButton)
                            .aria_label(option.clone())
                            .aria_selected(on)
                            .px(px(10.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .when(on, |this| this.bg(t.surface_active))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(if on { t.text } else { t.text_secondary })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.scope = ix;
                                cx.notify();
                            }))
                            .child(option)
                    }),
                ))
        });
        let keys =
            if self.scopes.is_some() { "↑↓ move · Tab where · Enter pick · S star" } else { "↑↓ move · Enter pick · S star" };
        div()
            .id("model-picker")
            .flex()
            .flex_col()
            .gap(px(1.))
            .when(self.embedded, |this| this.w_full())
            .when(!self.embedded, |this| {
                this.w(px(if self.effort.is_some() { 330. } else { 440. }))
                    .p(px(6.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(t.border_default)
                    .bg(t.raised_bg)
                    .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
                    .occlude()
            })
            .capture_action(cx.listener(Self::move_up))
            .capture_action(cx.listener(Self::move_down))
            .capture_action(cx.listener(Self::back))
            .capture_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(Self::dismiss))
            .capture_key_down(cx.listener(Self::key_down))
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
            .children(scope)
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
                    .border_color(t.border_subtle)
                    .when(!self.embedded, |this| {
                        this.child(
                            div()
                                .id("model-picker-add-provider")
                                .role(accesskit::Role::Link)
                                .aria_label("Add a provider")
                                .text_size(px(12.))
                                .line_height(px(15.))
                                .text_color(t.blue)
                                .cursor_pointer()
                                .hover(|this| this.underline())
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(ModelPickerEvent::AddProvider)))
                                .child("Add a provider"),
                        )
                    })
                    .child(div().flex_1())
                    .child(div().text_size(px(11.)).line_height(px(13.)).text_color(t.text_faint).child(keys)),
            )
    }
}

// ----- Opening it -----

/// Which way the picker opens from its control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Side {
    /// Under the control, over it when there is more room there.
    #[default]
    Auto,
    /// Over the control (the chat box's model pill).
    Above,
    /// Left of the control, level with it (a popover's row).
    Left,
}

type OnPick = Rc<dyn Fn(Arc<str>, usize, &mut Window, &mut App)>;
type OnEffort = Rc<dyn Fn(Arc<str>, &mut Window, &mut App)>;

/// How a place that chooses a model opens the picker: the model in use
/// there, the filters it starts with, the effort row, what a pick applies
/// to, and where it opens.
pub struct Request {
    key: SharedString,
    current: Option<Arc<str>>,
    filters: Filters,
    effort: Option<(Arc<str>, OnEffort)>,
    scopes: Option<(SharedString, Vec<SharedString>)>,
    at: Option<Bounds<Pixels>>,
    side: Side,
    shift: Pixels,
}

impl Request {
    /// `key` names the control: a second click on it closes the picker, and
    /// [`anchor`] in it records where it opens. `current` is checked.
    pub fn new(key: impl Into<SharedString>, current: Option<Arc<str>>) -> Self {
        Self {
            key: key.into(),
            current,
            filters: Filters::default(),
            effort: None,
            scopes: None,
            at: None,
            side: Side::Auto,
            shift: px(0.),
        }
    }

    /// Starts with the Tools filter on (an agent's model).
    pub fn tools(mut self) -> Self {
        self.filters.tools = true;
        self
    }

    /// The effort row at `level` (the compact picker); `set` gets a new one.
    pub fn effort(mut self, level: Arc<str>, set: impl Fn(Arc<str>, &mut Window, &mut App) + 'static) -> Self {
        self.effort = Some((level, Rc::new(set)));
        self
    }

    /// A row choosing what a pick applies to ("Just this run", "Save to the
    /// flow"); the pick gets the chosen one's index.
    pub fn scopes(mut self, label: &'static str, options: &[&'static str]) -> Self {
        self.scopes = Some((label.into(), options.iter().map(|option| SharedString::from(*option)).collect()));
        self
    }

    /// Open from `bounds` (window coordinates), not the control's anchor.
    pub fn at(mut self, bounds: Bounds<Pixels>) -> Self {
        self.at = Some(bounds);
        self
    }

    pub fn side(mut self, side: Side) -> Self {
        self.side = side;
        self
    }

    /// Move it right by `shift` (left when negative) from the control's left.
    pub fn shift(mut self, shift: Pixels) -> Self {
        self.shift = shift;
        self
    }

    /// Open it, or close it when this control's is open; `picked` gets the
    /// model (`provider/id`) and the scope's index.
    pub fn open(self, window: &mut Window, cx: &mut App, picked: impl Fn(Arc<str>, usize, &mut Window, &mut App) + 'static) {
        if is_open(&self.key, cx) {
            close(false, cx);
            window.blur(cx);
            return;
        }
        close(false, cx);
        let anchor = self
            .at
            .or_else(|| cx.try_global::<Anchors>().and_then(|anchors| anchors.0.get(&self.key).copied()))
            .unwrap_or_else(|| Bounds::new(window.mouse_position(), size(px(1.), px(1.))));
        let restore = window.focused(cx);
        let picker = cx.new(|cx| ModelPicker::new(&self, window, cx));
        let picked: OnPick = Rc::new(picked);
        let on_effort = self.effort.map(|(_, set)| set);
        let events = window.subscribe(&picker, cx, move |picker, event: &ModelPickerEvent, window, cx| match event {
            ModelPickerEvent::Picked(model) => {
                let scope = picker.read(cx).scope();
                let picked = picked.clone();
                close(true, cx);
                picked(model.clone(), scope, window, cx);
            }
            ModelPickerEvent::Effort(level) => {
                if let Some(set) = &on_effort {
                    set(level.clone(), window, cx);
                }
            }
            ModelPickerEvent::AddProvider => {
                close(true, cx);
                window.defer(cx, |window, cx| dialog::open(Dialog::catalog(), window, cx));
            }
            ModelPickerEvent::Connect(provider) => {
                close(true, cx);
                let step = Dialog::connect(provider.clone());
                window.defer(cx, move |window, cx| dialog::open(step, window, cx));
            }
            ModelPickerEvent::Dismissed => {
                close(true, cx);
            }
        });
        cx.set_global(Opened(Some(Open {
            key: self.key,
            window: window.window_handle(),
            picker,
            anchor,
            follows: self.at.is_none(),
            side: self.side,
            shift: self.shift,
            drawn: Rc::new(Cell::new(None)),
            restore,
            _events: events,
        })));
        cx.refresh_windows();
    }
}

/// The open picker.
struct Open {
    key: SharedString,
    window: AnyWindowHandle,
    picker: Entity<ModelPicker>,
    anchor: Bounds<Pixels>,
    /// Whether it follows its control's anchor (a list scrolling).
    follows: bool,
    side: Side,
    shift: Pixels,
    /// Where it was drawn last.
    drawn: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// What had the focus before it opened, and gets it back.
    restore: Option<FocusHandle>,
    _events: Subscription,
}

#[derive(Default)]
struct Opened(Option<Open>);

impl Global for Opened {}

/// Where the controls that open the picker were drawn last, by key.
#[derive(Default)]
struct Anchors(std::collections::HashMap<SharedString, Bounds<Pixels>>);

impl Global for Anchors {}

/// Records where the control it is in (which must be `relative`) was
/// drawn, for the picker it opens with `key`.
pub fn anchor(key: impl Into<SharedString>) -> impl IntoElement {
    let key = key.into();
    canvas(
        move |bounds, _, cx| {
            let anchors = &mut cx.default_global::<Anchors>().0;
            if anchors.get(&key) != Some(&bounds) {
                anchors.insert(key, bounds);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Whether the picker is open from the control `key`.
pub fn is_open(key: &str, cx: &App) -> bool {
    cx.try_global::<Opened>().and_then(|opened| opened.0.as_ref()).is_some_and(|open| &*open.key == key)
}

/// The key of the control the open picker opened from.
pub fn open_key(cx: &App) -> Option<SharedString> {
    cx.try_global::<Opened>().and_then(|opened| opened.0.as_ref()).map(|open| open.key.clone())
}

/// Whether a press at `position` lands in the open picker: what closes
/// when pressed outside it keeps open then.
pub fn holds(position: Point<Pixels>, cx: &App) -> bool {
    cx.try_global::<Opened>()
        .and_then(|opened| opened.0.as_ref())
        .and_then(|open| open.drawn.get())
        .is_some_and(|drawn| drawn.contains(&position))
}

/// Close the open picker, giving the focus back to what had it (`restore`:
/// not after a press elsewhere, which focuses what it pressed, nor when what
/// it opened from closes); `false` when none was open.
pub fn close(restore: bool, cx: &mut App) -> bool {
    let Some(open) = cx.try_global::<Opened>().is_some().then(|| cx.global_mut::<Opened>().0.take()).flatten() else {
        return false;
    };
    if let Some(focus) = open.restore.filter(|_| restore) {
        let window = open.window;
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| focus.focus(window, cx));
        });
    }
    cx.refresh_windows();
    true
}

/// How tall the picker gets at most, to choose a side.
const TALLEST: f32 = 470.;
/// Space between the picker and its control.
const GAP: f32 = 4.;

/// Where the picker's corner goes, and which corner, for a control at
/// `anchor` in a window `viewport` tall.
fn placement(anchor: Bounds<Pixels>, side: Side, shift: Pixels, viewport: Pixels) -> (Point<Pixels>, Anchor) {
    let below = (point(anchor.left() + shift, anchor.bottom() + px(GAP)), Anchor::TopLeft);
    let above = (point(anchor.left() + shift, anchor.top() - px(GAP)), Anchor::BottomLeft);
    let room_below = viewport - anchor.bottom();
    match side {
        Side::Left => (point(anchor.left() - px(GAP), anchor.top() - px(6.)), Anchor::TopRight),
        Side::Above => above,
        Side::Auto if room_below >= px(TALLEST) || room_below >= anchor.top() => below,
        Side::Auto => above,
    }
}

/// The open picker, over `window` when it opened there: the window draws
/// it once, over everything.
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let open = cx.try_global::<Opened>()?.0.as_ref().filter(|open| open.window == window.window_handle())?;
    let anchor = open
        .follows
        .then(|| cx.try_global::<Anchors>().and_then(|anchors| anchors.0.get(&open.key).copied()))
        .flatten()
        .unwrap_or(open.anchor);
    let (position, corner) = placement(anchor, open.side, open.shift, window.viewport_size().height);
    let offset_y = match corner {
        Anchor::BottomLeft | Anchor::BottomRight => 6.,
        _ => -6.,
    };
    let picker = crate::motion::pop_in(
        ElementId::NamedInteger("model-picker-in".into(), open.picker.entity_id().as_u64()),
        open.picker.clone(),
        offset_y,
        cx,
    );
    Some(
        deferred(
            anchored().position(position).anchor(corner).snap_to_window_with_margin(px(8.)).child(
                div()
                    .relative()
                    // A press on its control is the control's: it closes it.
                    .on_mouse_down_out(move |event: &MouseDownEvent, _, cx| {
                        if !anchor.contains(&event.position) {
                            close(false, cx);
                        }
                    })
                    .child(picker)
                    .child(bounds_probe(open.drawn.clone())),
            ),
        )
        .with_priority(3)
        .into_any_element(),
    )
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
            efforts: Vec::new(),
        }
    }

    #[test]
    fn the_effort_row_offers_what_the_model_accepts() {
        let words = |accepted: &[Effort], level| -> Vec<String> {
            effort_row(accepted, level).into_iter().map(|(word, _, on)| if on { format!("[{word}]") } else { word.into() }).collect()
        };
        let every = [Effort::Minimal, Effort::Low, Effort::Medium, Effort::High, Effort::XHigh, Effort::Max];
        assert_eq!(words(&every, "xhigh"), ["low", "medium", "high", "[xhigh]", "max"]);
        assert_eq!(words(&every[..5], "max"), ["low", "medium", "high", "[xhigh]"], "a level it lacks runs as the next lower one");
        assert_eq!(words(&every[3..], "low"), ["[high]", "xhigh", "max"], "or as its lowest");
        assert_eq!(words(&[], "medium"), ["low", "[medium]", "high"], "a model dove knows no levels of");
        assert_eq!(words(&every, "off"), ["low", "medium", "high", "xhigh", "max"]);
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
        let base = Inputs {
            models: &models,
            unconnected: &[],
            starred: &starred,
            recent: &recent,
            query: "",
            filters: Filters::default(),
            provider: None,
            compact: false,
        };
        assert_eq!(
            names(&lines(&base)),
            [
                "# STARRED",
                "Opus 5.5",
                "llama 3.3 70B",
                "# RECENT",
                "GPT-5",
                "# ALL MODELS",
                "Anthropic 2",
                "OpenRouter 1 shown of 2",
                "Ollama 1"
            ]
        );
        let compact = Inputs { compact: true, ..base };
        assert_eq!(
            names(&lines(&compact)),
            ["# STARRED", "Opus 5.5", "llama 3.3 70B", "# RECENT", "GPT-5"],
            "the compact list leaves the rest to search"
        );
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
        let input = Inputs {
            models: &models,
            unconnected: &unconnected,
            starred: &starred,
            recent: &[],
            query: "llama",
            filters: Filters::default(),
            provider: None,
            compact: false,
        };
        assert_eq!(
            names(&lines(&input)),
            [
                "# STARRED",
                "llama 3.3 70B",
                "# OPENROUTER",
                "Llama 4 Maverick",
                "Llama 3.1 405B (hidden)",
                "# NOT CONNECTED YET",
                "Llama 3.3 70B (connect)"
            ]
        );
        assert!(is_fast(&unconnected[0]), "Groq is fast");
        assert!(is_free(&models[2].0));
    }

    #[test]
    fn search_ignores_separators_like_dashes_and_dots() {
        let qwen_flash = choice("venice", "qwen-3-8-flash", "Qwen 3.8 Flash", "Venice", Some(0.14));
        let qwen_raw = choice("venice", "qwen-3-8-max", "qwen-3-8-max", "Venice", Some(2.5));
        let deepseek = choice("venice", "deepseek-v4-1-flash-1017", "DeepSeek v4.1 Flash (1017)", "Venice", Some(0.3));
        assert!(matches(&qwen_flash, "qwen 3 8"));
        assert!(matches(&qwen_flash, "qwen-3-8"));
        assert!(matches(&qwen_flash, "qwen 3.8"));
        assert!(matches(&qwen_raw, "qwen 3 8"));
        assert!(matches(&qwen_raw, "qwen 3.8"));
        assert!(matches(&deepseek, "deepseek 4.1"));
        assert!(matches(&deepseek, "deepseek-v4.1"));
        assert!(matches(&deepseek, "deepseek v4 1"));
    }

    #[test]
    fn colliding_or_long_model_names_show_their_model_id_subtitle() {
        let models = vec![
            (choice("venice", "deepseek-v4-1-flash", "DeepSeek V4.1 Flash", "Venice", Some(0.3)), true),
            (choice("venice", "deepseek-v4-1-flash-1017", "DeepSeek v4.1 Flash (1017)", "Venice", Some(0.3)), true),
            (choice("venice", "deepseek-v4-1-flash-1017-ultrafast", "DeepSeek V4.1 Flash 1017 Ultrafast", "Venice", Some(3.)), true),
            (choice("venice", "deepseek-v4-1-flash-1017-uncensored", "DeepSeek V4.1 Flash 1017 Uncensored", "Venice", Some(0.33)), true),
            (choice("venice", "deepseek-v4-1-flash-uncensored", "DeepSeek V4.1 Flash Uncensored", "Venice", Some(0.33)), true),
            (choice("anthropic", "opus", "Opus 5.5", "Anthropic", Some(15.)), true),
        ];
        let input = Inputs {
            models: &models,
            unconnected: &[],
            starred: &[],
            recent: &[],
            query: "deepseek",
            filters: Filters::default(),
            provider: None,
            compact: true,
        };
        let list = lines(&input);
        let subs = model_subtitles(&list);
        assert_eq!(
            subs,
            vec![
                None,
                Some("deepseek-v4-1-flash".into()),
                Some("deepseek-v4-1-flash-1017".into()),
                Some("deepseek-v4-1-flash-1017-ultrafast".into()),
                Some("deepseek-v4-1-flash-1017-uncensored".into()),
                Some("deepseek-v4-1-flash-uncensored".into()),
            ]
        );
        assert_eq!(in_provider_sections(&list), vec![true, true, true, true, true, true]);
    }
}
