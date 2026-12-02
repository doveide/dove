//! The model picker: a glass card that rises from the agent composer's model
//! button. A search field on top fuzzy-matches name, provider and id; below
//! it the current model, the recently picked ones (kept in settings) and
//! every model grouped under collapsible provider headers. While searching
//! the groups show all their matches, best group first. Each model row opens
//! with its provider's logo.
//!
//! Keyboard: ↑/↓ move, ↵ picks a model (or folds a provider), →/← unfold and
//! fold the selected provider, Esc dismisses. Rows live in a `uniform_list`,
//! so a catalogue of a thousand models costs only the visible rows.

use std::{
    collections::{HashMap, HashSet, hash_map::Entry as MapEntry},
    f32::consts::FRAC_PI_2,
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::ModelInfo;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    chrome::provider_logo,
    fuzzy, motion,
    settings::Settings,
    theme::{Tokens, tokens},
};

const WIDTH: Pixels = px(380.);
const PADDING: Pixels = px(6.);
const SEARCH_HEIGHT: Pixels = px(32.);
/// Space between the search field and the list.
const SEARCH_GAP: Pixels = px(4.);
const FOOTER_HEIGHT: Pixels = px(30.);
/// The list's share of the card's 460px: what the padding (2 × 6), the
/// search field (32), its gap (4), the separator (9) and the footer (30)
/// leave.
const LIST_MAX_HEIGHT: Pixels = px(373.);
const ROW_HEIGHT: Pixels = px(28.);
/// A row plus the 1px gap below it.
const ROW_PITCH: Pixels = px(29.);
const ROW_RADIUS: Pixels = px(8.);
/// Space between a row's chevron, label and trailing marks.
const ROW_GAP: Pixels = px(8.);
/// Left inset of a model row inside a provider group: the header's padding,
/// chevron and gap, so model names line up with the provider name.
const GROUP_INDENT: Pixels = px(28.);
const CHECK_SIZE: Pixels = px(14.);
/// The provider logo before a model's name.
const LOGO_SIZE: Pixels = px(12.);
/// Widest the mono provider/id detail at the right of a row gets.
const DETAIL_MAX_WIDTH: Pixels = px(170.);
/// Lift of the card above the button it rises from (negative: upwards).
const ANCHOR_OFFSET: Pixels = px(-6.);
/// Providers unfolded when the picker opens without a query.
const OPEN_PROVIDERS: usize = 2;
/// Recently picked model ids kept in settings.
const RECENT_LIMIT: usize = 5;

/// Providers that serve another's models on another plan, with the tag
/// their rows wear where both list a model: Anthropic's metered API beside
/// the Claude subscription (`anthropic-api/claude-…` and `anthropic/claude-…`).
const TWINS: [(&str, &str, &str); 1] = [("anthropic-api", "anthropic", "API")];

/// The tag of `provider`'s model `id` when `listed(twin, id)` says its twin
/// provider offers the same model ([`TWINS`]).
pub(crate) fn twin_tag(provider: &str, id: &str, listed: impl Fn(&str, &str) -> bool) -> Option<&'static str> {
    TWINS.iter().find(|(own, twin, _)| *own == provider && listed(twin, id)).map(|(.., tag)| *tag)
}

/// The small grey tag after a model's name (`API`).
pub(crate) fn tag_chip(tag: &'static str, t: &Tokens) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .rounded(px(4.))
        .bg(t.raised_bg)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.text_secondary)
        .child(tag)
}

/// Base durations, scaled by the pace in `motion::duration`.
const ROW_IN: Duration = Duration::from_millis(180);
const SELECT_FADE: Duration = Duration::from_millis(120);
const CHEVRON_TURN: Duration = Duration::from_millis(160);

#[derive(Clone, Debug)]
pub enum ModelPickerEvent {
    /// The user picked this model id.
    Selected(Arc<str>),
    /// Escape or a click outside.
    Dismissed,
}

struct Model {
    id: Arc<str>,
    name: SharedString,
    /// Index into `ModelPicker::groups`; `None` for a current model the
    /// agent reports but does not list.
    group: Option<usize>,
    /// Shown at the right of the row inside its provider group: the id
    /// without a leading `provider/`, unless it just repeats the name.
    grouped_detail: Option<SharedString>,
    /// Shown at the right in the Current and Recent sections: the provider,
    /// or the full id when another model has the same name and provider.
    flat_detail: Option<SharedString>,
    /// Name, provider and id, for the fuzzy match.
    haystack: String,
    /// Its provider's logo, when it has one.
    logo: Option<&'static str>,
    /// A small tag after the name that tells it from the same model of a
    /// twin provider (`API`).
    tag: Option<&'static str>,
}

struct Group {
    label: SharedString,
    /// Indexes into `ModelPicker::models`, in catalogue order.
    members: Vec<usize>,
    count: SharedString,
}

enum Entry {
    /// A muted section label ("Current", "Recent", "Providers"), with a
    /// hairline above it when a section precedes it.
    Section { label: &'static str, separated: bool },
    /// A provider header with its model count (match count while searching).
    Provider { group: usize, count: SharedString },
    /// A model row; `grouped` when it sits under a provider header.
    Model { model: usize, grouped: bool },
}

/// Rows in `rows` fade in, staggered: on open and when a provider unfolds.
struct Appear {
    started: Instant,
    rows: Range<usize>,
}

/// A provider's chevron turning after it was folded or unfolded.
struct Turn {
    group: usize,
    expanded: bool,
    started: Instant,
}

pub struct ModelPicker {
    models: Vec<Model>,
    groups: Vec<Group>,
    /// Index into `models` of the session's current model.
    current: Option<usize>,
    /// Recently picked models (indexes into `models`), newest first, without
    /// the current one.
    recent: Vec<usize>,
    collapsed: Vec<bool>,
    anchor: Bounds<Pixels>,
    search: Entity<InputState>,
    searching: bool,
    entries: Vec<Entry>,
    selected: Option<usize>,
    /// The previously selected entry and when the selection moved, for the fade.
    selection_moved: Option<(Option<usize>, Instant)>,
    appear: Option<Appear>,
    turn: Option<Turn>,
    scroll: UniformListScrollHandle,
    count_label: SharedString,
    /// Some model has a logo, so every row keeps room for one.
    logos: bool,
    _subscription: Subscription,
}

impl EventEmitter<ModelPickerEvent> for ModelPicker {}

impl Focusable for ModelPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        Focusable::focus_handle(self.search.read(cx), cx)
    }
}

fn ease_out(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

/// Progress of a timeline that began at `started` and lasts `total`.
fn progress(started: Instant, total: Duration) -> f32 {
    if total.is_zero() {
        return 1.;
    }
    (started.elapsed().as_secs_f32() / total.as_secs_f32()).min(1.)
}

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

/// `1235` → `1,235`.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Turn the agent's model list into rows and provider groups: repeated ids
/// are dropped, models that share a name and provider but not an id are
/// kept and show their id. Providers keep their first-seen order, models
/// without one go last.
fn catalog(infos: Vec<ModelInfo>) -> (Vec<Model>, Vec<Group>) {
    let mut seen: HashSet<Arc<str>> = HashSet::with_capacity(infos.len());
    let mut kept: Vec<ModelInfo> = Vec::with_capacity(infos.len());
    let mut ambiguous: Vec<bool> = Vec::with_capacity(infos.len());
    let mut first_of: HashMap<(Arc<str>, Option<Arc<str>>), usize> = HashMap::new();
    for info in infos {
        if !seen.insert(info.id.clone()) {
            continue;
        }
        let ix = kept.len();
        match first_of.entry((info.name.clone(), info.provider.clone())) {
            MapEntry::Occupied(first) => {
                ambiguous[*first.get()] = true;
                ambiguous.push(true);
            }
            MapEntry::Vacant(slot) => {
                slot.insert(ix);
                ambiguous.push(false);
            }
        }
        kept.push(info);
    }

    let mut groups: Vec<Group> = Vec::new();
    let mut group_of: HashMap<Arc<str>, usize> = HashMap::new();
    let mut unnamed: Vec<usize> = Vec::new();
    let mut models = Vec::with_capacity(kept.len());
    for (ix, info) in kept.into_iter().enumerate() {
        let group = match &info.provider {
            Some(provider) => {
                let group = *group_of.entry(provider.clone()).or_insert_with(|| {
                    groups.push(Group {
                        label: SharedString::from(provider.clone()),
                        members: Vec::new(),
                        count: SharedString::default(),
                    });
                    groups.len() - 1
                });
                groups[group].members.push(ix);
                Some(group)
            }
            None => {
                unnamed.push(ix);
                None
            }
        };
        let short_id = info
            .provider
            .as_deref()
            .and_then(|provider| info.id.strip_prefix(provider))
            .and_then(|rest| rest.strip_prefix('/'))
            .unwrap_or(&*info.id);
        let grouped_detail = (ambiguous[ix] || !short_id.eq_ignore_ascii_case(&info.name))
            .then(|| SharedString::from(short_id.to_string()));
        let flat_detail = if ambiguous[ix] {
            Some(SharedString::from(info.id.clone()))
        } else {
            info.provider
                .clone()
                .map(SharedString::from)
                .or_else(|| grouped_detail.clone())
        };
        let haystack = format!(
            "{} {} {}",
            info.name,
            info.provider.as_deref().unwrap_or_default(),
            info.id
        );
        let logo = provider_logo::logo(&info.id, info.provider.as_deref());
        let tag = info
            .provider
            .as_deref()
            .and_then(|provider| twin_tag(provider, short_id, |twin, id| seen.contains(format!("{twin}/{id}").as_str())));
        models.push(Model {
            id: info.id,
            name: SharedString::from(info.name),
            group,
            grouped_detail,
            flat_detail,
            haystack,
            logo,
            tag,
        });
    }
    if !unnamed.is_empty() {
        let group = groups.len();
        for &ix in &unnamed {
            models[ix].group = Some(group);
        }
        groups.push(Group {
            label: if groups.is_empty() { "Models" } else { "Other" }.into(),
            members: unnamed,
            count: SharedString::default(),
        });
    }
    for group in &mut groups {
        group.count = thousands(group.members.len()).into();
    }
    (models, groups)
}

/// Put `id` first in the stored recent models.
fn remember(id: &str) {
    let mut stored = Settings::load();
    stored.recent_models.retain(|recent| recent != id);
    stored.recent_models.insert(0, id.to_string());
    stored.recent_models.truncate(RECENT_LIMIT);
    if let Err(err) = stored.save() {
        log::warn!("could not save settings: {err:#}");
    }
}

impl ModelPicker {
    /// A picker over `models` with `current` checked, rising from `anchor`
    /// (the model button's window bounds). The search field takes focus.
    pub fn new(
        models: Vec<ModelInfo>,
        current: Option<Arc<str>>,
        anchor: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search models…"));
        search.update(cx, |state, cx| state.focus(window, cx));
        let subscription = cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.query_changed(cx);
            }
        });

        let (mut models, groups) = catalog(models);
        let total = models.len();
        let count_label = format!("{} model{}", thousands(total), if total == 1 { "" } else { "s" });

        let index: HashMap<&str, usize> = models
            .iter()
            .enumerate()
            .map(|(ix, model)| (&*model.id, ix))
            .collect();
        let found = current.as_deref().map(|id| index.get(id).copied());
        let recent: Vec<usize> = Settings::load()
            .recent_models
            .iter()
            .filter_map(|id| index.get(id.as_str()).copied())
            .filter(|&ix| found != Some(Some(ix)))
            .take(RECENT_LIMIT)
            .collect();
        // A current model the agent does not list still shows as current.
        let current = match (found, current) {
            (Some(Some(ix)), _) => Some(ix),
            (Some(None), Some(id)) => {
                models.push(Model {
                    name: SharedString::from(id.clone()),
                    logo: provider_logo::logo(&id, None),
                    id,
                    group: None,
                    grouped_detail: None,
                    flat_detail: None,
                    haystack: String::new(),
                    tag: None,
                });
                Some(models.len() - 1)
            }
            _ => None,
        };

        let collapsed = (0..groups.len()).map(|group| group >= OPEN_PROVIDERS).collect();
        let logos = models.iter().any(|model| model.logo.is_some());
        let mut this = Self {
            models,
            groups,
            current,
            recent,
            collapsed,
            anchor,
            search,
            searching: false,
            entries: Vec::new(),
            selected: None,
            selection_moved: None,
            appear: None,
            turn: None,
            scroll: UniformListScrollHandle::new(),
            count_label: count_label.into(),
            logos,
            _subscription: subscription,
        };
        this.rebuild(cx);
        this.selected = this
            .entries
            .iter()
            .position(|entry| matches!(entry, Entry::Model { model, .. } if Some(*model) == this.current))
            .or_else(|| this.next_selectable(0..this.entries.len()));
        this.appear = Some(Appear {
            started: Instant::now(),
            rows: 0..this.entries.len(),
        });
        this
    }

    /// Follow the model button when the pane moves or resizes.
    pub fn set_anchor(&mut self, anchor: Bounds<Pixels>, cx: &mut Context<Self>) {
        if self.anchor != anchor {
            self.anchor = anchor;
            cx.notify();
        }
    }

    fn rebuild(&mut self, cx: &App) {
        let query = self.search.read(cx).value();
        let query = query.trim();
        self.searching = !query.is_empty();
        self.entries.clear();
        if self.searching {
            self.push_matches(query);
        } else {
            self.push_browse();
        }
    }

    fn push_browse(&mut self) {
        let mut separated = false;
        if let Some(model) = self.current {
            self.entries.push(Entry::Section {
                label: "Current",
                separated,
            });
            self.entries.push(Entry::Model { model, grouped: false });
            separated = true;
        }
        if !self.recent.is_empty() {
            self.entries.push(Entry::Section {
                label: "Recent",
                separated,
            });
            self.entries.extend(
                self.recent
                    .iter()
                    .map(|&model| Entry::Model { model, grouped: false }),
            );
            separated = true;
        }
        if separated && !self.groups.is_empty() {
            self.entries.push(Entry::Section {
                label: "Providers",
                separated,
            });
        }
        for (group, data) in self.groups.iter().enumerate() {
            self.entries.push(Entry::Provider {
                group,
                count: data.count.clone(),
            });
            if !self.collapsed[group] {
                self.entries.extend(
                    data.members
                        .iter()
                        .map(|&model| Entry::Model { model, grouped: true }),
                );
            }
        }
    }

    /// Every match, grouped by provider; groups ordered by their best match,
    /// models within a group best first.
    fn push_matches(&mut self, query: &str) {
        let hits = fuzzy::rank_labeled(
            query,
            self.models
                .iter()
                .map(|model| (model.name.as_str(), model.haystack.as_str())),
            usize::MAX,
        );
        let mut order: Vec<usize> = Vec::new();
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); self.groups.len()];
        for hit in hits {
            let Some(group) = self.models[hit.ix].group else {
                continue;
            };
            if buckets[group].is_empty() {
                order.push(group);
            }
            buckets[group].push(hit.ix);
        }
        for group in order {
            let members = std::mem::take(&mut buckets[group]);
            self.entries.push(Entry::Provider {
                group,
                count: thousands(members.len()).into(),
            });
            self.entries.extend(
                members
                    .into_iter()
                    .map(|model| Entry::Model { model, grouped: true }),
            );
        }
    }

    fn query_changed(&mut self, cx: &mut Context<Self>) {
        self.rebuild(cx);
        self.appear = None;
        let first = self.next_selectable(0..self.entries.len());
        self.move_selection(first);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// Provider headers fold only while browsing; models always pick.
    fn selectable(&self, ix: usize) -> bool {
        match self.entries.get(ix) {
            Some(Entry::Model { .. }) => true,
            Some(Entry::Provider { .. }) => !self.searching,
            _ => false,
        }
    }

    fn next_selectable(&self, mut range: Range<usize>) -> Option<usize> {
        range.find(|&ix| self.selectable(ix))
    }

    fn move_selection(&mut self, to: Option<usize>) {
        if to != self.selected {
            self.selection_moved = Some((self.selected, Instant::now()));
            self.selected = to;
        }
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.selected == Some(ix) || !self.selectable(ix) {
            return;
        }
        self.move_selection(Some(ix));
        cx.notify();
    }

    /// ↑/↓: the next selectable entry, keeping a section label above it in view.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let next = match self.selected {
            None => self.next_selectable(0..self.entries.len()),
            Some(from) if forward => self.next_selectable(from + 1..self.entries.len()),
            Some(from) => (0..from).rev().find(|&ix| self.selectable(ix)),
        };
        let Some(ix) = next else {
            return;
        };
        self.move_selection(Some(ix));
        let labelled = ix > 0 && matches!(self.entries[ix - 1], Entry::Section { .. });
        let reveal = if !forward && labelled { ix - 1 } else { ix };
        self.scroll.scroll_to_item(reveal, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn set_collapsed(&mut self, group: usize, collapsed: bool, cx: &mut Context<Self>) {
        if self.searching || self.collapsed[group] == collapsed {
            return;
        }
        self.collapsed[group] = collapsed;
        let now = Instant::now();
        self.turn = Some(Turn {
            group,
            expanded: !collapsed,
            started: now,
        });
        self.rebuild(cx);
        let header = self
            .entries
            .iter()
            .position(|entry| matches!(entry, Entry::Provider { group: g, .. } if *g == group));
        if let Some(header) = header {
            // The header keeps its index; rows after it come or go.
            self.selected = Some(header);
            self.selection_moved = None;
            if !collapsed {
                let first = header + 1;
                self.appear = Some(Appear {
                    started: now,
                    rows: first..first + self.groups[group].members.len(),
                });
            }
        }
        cx.notify();
    }

    fn choose(&mut self, model: usize, cx: &mut Context<Self>) {
        let id = self.models[model].id.clone();
        remember(&id);
        cx.emit(ModelPickerEvent::Selected(id));
    }

    /// Click or ↵: models pick, provider headers fold or unfold.
    fn activate(&mut self, ix: usize, cx: &mut Context<Self>) {
        match self.entries.get(ix) {
            Some(&Entry::Model { model, .. }) => self.choose(model, cx),
            Some(&Entry::Provider { group, .. }) => {
                let collapsed = self.collapsed[group];
                self.set_collapsed(group, !collapsed, cx);
            }
            _ => {}
        }
    }

    fn selected_provider(&self) -> Option<usize> {
        match self.entries.get(self.selected?) {
            Some(&Entry::Provider { group, .. }) if !self.searching => Some(group),
            _ => None,
        }
    }

    // These run in the capture phase, ahead of the search input's own
    // bindings; a handled key stops there, an unhandled one reaches the input.

    fn move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.step(false, cx);
    }

    fn move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.step(true, cx);
    }

    /// → unfolds the selected provider; elsewhere it moves the caret.
    fn move_right(&mut self, _: &MoveRight, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(group) = self.selected_provider() {
            cx.stop_propagation();
            self.set_collapsed(group, false, cx);
        }
    }

    /// ← folds the selected provider; elsewhere it moves the caret.
    fn move_left(&mut self, _: &MoveLeft, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(group) = self.selected_provider() {
            cx.stop_propagation();
            self.set_collapsed(group, true, cx);
        }
    }

    fn confirm(&mut self, _: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if let Some(ix) = self.selected {
            self.activate(ix, cx);
        }
    }

    fn dismiss(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        cx.emit(ModelPickerEvent::Dismissed);
    }

    /// How strongly row `ix` shows the hover tint: the selection fades in on
    /// the new row and out on the old one.
    fn selection_alpha(&self, ix: usize, window: &mut Window, cx: &App) -> f32 {
        let selected = self.selected == Some(ix);
        match self.selection_moved {
            Some((previous, moved)) => {
                let p = ease_out(progress(moved, motion::duration(SELECT_FADE, cx)));
                if p < 1. {
                    window.request_animation_frame();
                }
                if selected {
                    p
                } else if previous == Some(ix) {
                    1. - p
                } else {
                    0.
                }
            }
            None => selected as u8 as f32,
        }
    }

    /// Entrance progress of row `ix`, while it is still fading in.
    fn entrance(&self, ix: usize, window: &mut Window, cx: &App) -> Option<f32> {
        let appear = self.appear.as_ref()?;
        if !appear.rows.contains(&ix) {
            return None;
        }
        let delay = motion::stagger(ix - appear.rows.start, cx);
        let total = delay + motion::duration(ROW_IN, cx);
        let shown = ease_out(motion::delayed(progress(appear.started, total), delay, total));
        if shown < 1. {
            window.request_animation_frame();
            Some(shown)
        } else {
            None
        }
    }

    fn chevron_angle(&self, group: usize, window: &mut Window, cx: &App) -> f32 {
        let value = match &self.turn {
            Some(turn) if turn.group == group && !self.searching => {
                let p = ease_out(progress(turn.started, motion::duration(CHEVRON_TURN, cx)));
                if p < 1. {
                    window.request_animation_frame();
                }
                if turn.expanded { p } else { 1. - p }
            }
            _ => (self.searching || !self.collapsed[group]) as u8 as f32,
        };
        value * FRAC_PI_2
    }

    fn render_row(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let body: AnyElement = match &self.entries[ix] {
            Entry::Section { label, separated } => div()
                .relative()
                .h(ROW_HEIGHT)
                .flex()
                .items_end()
                .px(px(10.))
                .pb(px(5.))
                .text_size(t.status_size)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_muted)
                .when(*separated, |this| {
                    this.child(
                        div()
                            .absolute()
                            .top(px(3.))
                            .left(px(4.))
                            .right(px(4.))
                            .h(px(1.))
                            .bg(t.border),
                    )
                })
                .child(*label)
                .into_any_element(),
            Entry::Provider { group, count } => {
                let group = *group;
                let selection = self.selection_alpha(ix, window, cx);
                let angle = self.chevron_angle(group, window, cx);
                h_flex()
                    .id(ix)
                    .h(ROW_HEIGHT)
                    .px(px(8.))
                    .gap(ROW_GAP)
                    .rounded(ROW_RADIUS)
                    .bg(t.hover_bg.opacity(selection))
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size(px(12.))
                            .rotate(radians(angle))
                            .text_color(t.text_muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(t.row_size)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text_secondary)
                            .child(self.groups[group].label.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(count.clone()),
                    )
                    .when(!self.searching, |this| {
                        this.cursor_pointer()
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.select(ix, cx);
                                }
                            }))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.activate(ix, cx)))
                    })
                    .into_any_element()
            }
            Entry::Model { model, grouped } => {
                let selection = self.selection_alpha(ix, window, cx);
                let data = &self.models[*model];
                let current = self.current == Some(*model);
                let detail = if *grouped {
                    data.grouped_detail.clone()
                } else {
                    data.flat_detail.clone()
                };
                h_flex()
                    .id(ix)
                    .h(ROW_HEIGHT)
                    .pl(if *grouped { GROUP_INDENT } else { px(10.) })
                    .pr(px(8.))
                    .gap(ROW_GAP)
                    .rounded(ROW_RADIUS)
                    .cursor_pointer()
                    .bg(t.hover_bg.opacity(selection))
                    .when(self.logos, |this| {
                        this.child(match data.logo {
                            Some(logo) => svg().flex_none().path(logo).size(LOGO_SIZE).text_color(t.text_secondary),
                            None => svg().flex_none().size(LOGO_SIZE),
                        })
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(t.ui_size)
                            .text_color(t.text)
                            .when(current, |this| this.font_weight(FontWeight::MEDIUM))
                            .child(data.name.clone()),
                    )
                    .when_some(data.tag, |this, tag| this.child(tag_chip(tag, &t)))
                    .when_some(detail, |this, detail| {
                        this.child(
                            div()
                                .flex_none()
                                .max_w(DETAIL_MAX_WIDTH)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(detail),
                        )
                    })
                    .child(div().flex_none().w(CHECK_SIZE).when(current, |this| {
                        this.child(
                            Icon::new(IconName::Check)
                                .size(CHECK_SIZE)
                                .text_color(t.accent),
                        )
                    }))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.select(ix, cx);
                        }
                    }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.activate(ix, cx)))
                    .into_any_element()
            }
        };

        let row = div().relative().h(ROW_PITCH).pb(px(1.)).child(body);
        match self.entrance(ix, window, cx) {
            Some(shown) => row.opacity(shown).top(px((1. - shown) * 4.)).into_any_element(),
            None => row.into_any_element(),
        }
    }

    fn render_list(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let count = self.entries.len();
        if count == 0 {
            return div()
                .h(ROW_PITCH)
                .flex()
                .items_center()
                .px(px(10.))
                .text_size(t.row_size)
                .text_color(t.text_muted)
                .child(if self.searching {
                    "No matching models"
                } else {
                    "This agent lists no models"
                })
                .into_any_element();
        }
        let height = (ROW_PITCH * count as f32).min(LIST_MAX_HEIGHT);
        div()
            .w_full()
            .flex_none()
            .overflow_hidden()
            .child(
                uniform_list(
                    "model-picker-rows",
                    count,
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        range.map(|ix| this.render_row(ix, window, cx)).collect::<Vec<_>>()
                    }),
                )
                .size_full()
                .track_scroll(&self.scroll),
            )
            .with_spring(
                "model-picker-list-height",
                SpringAnimation::new(motion::spring_move()).to(height),
                |list, height| list.h(height),
            )
            .into_any_element()
    }
}

impl Render for ModelPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);

        // Drop finished timelines so steady frames do no animation work.
        if let Some((_, moved)) = self.selection_moved
            && progress(moved, motion::duration(SELECT_FADE, cx)) >= 1.
        {
            self.selection_moved = None;
        }
        if let Some(turn) = &self.turn
            && progress(turn.started, motion::duration(CHEVRON_TURN, cx)) >= 1.
        {
            self.turn = None;
        }
        if let Some(appear) = &self.appear {
            let total = motion::stagger(usize::MAX, cx) + motion::duration(ROW_IN, cx);
            if progress(appear.started, total) >= 1. {
                self.appear = None;
            }
        }

        let search = h_flex()
            .w_full()
            .h(SEARCH_HEIGHT)
            .px(px(8.))
            .gap(ROW_GAP)
            .flex_none()
            .rounded(px(9.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border)
            .text_size(t.row_size)
            .child(
                Icon::new(IconName::Search)
                    .size(px(14.))
                    .text_color(t.text_muted),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
                        .appearance(false)
                        .px_0()
                        .py_0()
                        .text_size(t.row_size),
                ),
            );

        let hint = |label: &'static str| {
            div()
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(label)
        };
        let footer = h_flex()
            .w_full()
            .h(FOOTER_HEIGHT)
            .px(px(8.))
            .gap(px(6.))
            .flex_none()
            .child(kbd("↑↓", &t))
            .child(hint("move"))
            .child(kbd("↵", &t))
            .child(hint("select"))
            .child(kbd("esc", &t))
            .child(hint("close"))
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(self.count_label.clone()),
            );

        let card = v_flex()
            .id(("model-picker", cx.entity_id().as_u64()))
            .relative()
            .w(WIDTH)
            .p(PADDING)
            .rounded(t.radius_popover)
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .occlude()
            .capture_action(cx.listener(Self::move_up))
            .capture_action(cx.listener(Self::move_down))
            .capture_action(cx.listener(Self::move_left))
            .capture_action(cx.listener(Self::move_right))
            .capture_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(Self::dismiss))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(ModelPickerEvent::Dismissed)))
            .child(search)
            .child(div().h(SEARCH_GAP).flex_none())
            .child(self.render_list(&t, cx))
            .child(div().w_full().flex_none().p(px(4.)).child(div().h(px(1.)).bg(t.border)))
            .child(footer)
            // Rise from the button: fade in, lift into place and widen from
            // the anchored corner with a slight overshoot.
            .with_spring(
                ("model-picker-in", cx.entity_id().as_u64()),
                SpringAnimation::new(motion::spring_pop()).to(1f32).from(0f32),
                |card, p| {
                    card.opacity(p.clamp(0., 1.))
                        .top(px((1. - p) * 10.))
                        .w(WIDTH * (0.96 + 0.04 * p))
                },
            );

        // Above the button, right edges aligned; below it when there is no
        // room above.
        deferred(
            anchored()
                .attach(self.anchor, Anchor::TopRight)
                .anchor(Anchor::BottomRight)
                .offset(point(px(0.), ANCHOR_OFFSET))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(1)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn info(provider: &str, id: &str, name: &str) -> ModelInfo {
        ModelInfo { id: format!("{provider}/{id}").into(), name: name.into(), provider: Some(provider.into()) }
    }

    #[test]
    fn the_anthropic_api_tags_the_models_the_subscription_also_lists() {
        let (models, groups) = catalog(vec![
            info("anthropic", "claude-opus-5-5", "Claude Opus 5.5"),
            info("anthropic-api", "claude-opus-5-5", "Claude Opus 5.5"),
            info("anthropic-api", "claude-haiku-4-5", "Claude Haiku 4.5"),
        ]);
        let tags: Vec<Option<&str>> = models.iter().map(|model| model.tag).collect();
        assert_eq!(tags, [None, Some("API"), None], "only where both list it");
        assert!(models.iter().all(|model| model.logo == Some("icons/providers/anthropic.svg")));
        assert_eq!(groups.iter().map(|group| group.label.as_ref()).collect::<Vec<_>>(), ["anthropic", "anthropic-api"]);
    }
}
