//! The Flow tab (frame B3, 227865): one data-flow question and its answer.
//!
//! - "Where does rcx come from?" (`value_origin`): what the value is in
//!   this function, in one sentence; when it is a parameter, what each
//!   caller passes for it ("Values passed by callers", `caller_args`), each
//!   with the expression and where that comes from. Follow goes to the
//!   instruction that makes it; Expand asks the same of a caller's own
//!   parameter, and the arrow at the question goes back.
//! - "Where does it go?" (`value_uses`): each use.
//!
//! Other parts ask with [`ask`]. Every source is inferred from the code;
//! the rows name the instruction each comes from, and the hint says so.

use std::collections::HashMap;

use dove_binary::wire::{
    excerpt,
    flow::{FlowPage, FlowQuestion, FlowRow, What},
    hex,
    origin::{Origin, Passed, PassedPage, ordinal},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::bottom::{self, Tool};
use super::references::{
    ask::{Active, Fetch, Listing, Page, ask as call},
    rows::{self, Pencil},
};
use crate::{
    binary::{
        learn::{self, Learn},
        session::{BinaryKey, BinarySession, Place, SessionEvent},
    },
    theme::{Tokens, tokens},
};

/// A site row's height in this pane.
const ROW_H: f32 = 26.;
/// The caller column here (the design's 138).
const CALLER_W: f32 = 138.;
/// The expression column.
const EXPRESSION_W: f32 = 120.;

/// A question for the Flow tab.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ask {
    pub question: FlowQuestion,
    /// What is asked about as the code shows it (`rcx`): "Where does rcx
    /// come from?".
    pub subject: Option<SharedString>,
    /// Where it is asked: "line 9 · the path passed to CreateFileW".
    pub context: Option<SharedString>,
}

/// Bring Flow forward with `ask` asked about `key`.
pub fn ask(session: &Entity<BinarySession>, key: BinaryKey, ask: Ask, window: &mut Window, cx: &mut App) {
    bottom::show_tool(session, Tool::Flow, None, window, cx);
    let view = cx.try_global::<Views>().and_then(|views| views.0.get(&session.entity_id())).and_then(WeakEntity::upgrade);
    if let Some(view) = view {
        view.update(cx, |view, cx| view.ask(key, ask, true, cx));
    }
}

#[derive(Default)]
struct Views(HashMap<EntityId, WeakEntity<FlowView>>);

impl Global for Views {}

/// The "in this function" answer of an origin question.
#[derive(Clone, Debug, Default)]
struct Inside {
    origin: Option<Origin>,
    fetch: Fetch,
}

pub struct FlowView {
    session: Entity<BinarySession>,
    learn: Entity<Learn>,
    key: Option<BinaryKey>,
    /// The questions asked, the one shown last: Expand adds one, the arrow
    /// takes it away.
    asked: Vec<Ask>,
    inside: Inside,
    passed: Listing<Passed>,
    /// The function and argument `passed` lists.
    passed_for: Option<(u64, u32)>,
    uses: Listing<FlowRow>,
    /// How many call sites each caller's own caller list has, for
    /// "its own first parameter · 2 callers".
    callers_of: HashMap<(u64, u32), usize>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl FlowView {
    pub fn new(session: Entity<BinarySession>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let learn = Learn::of(&session, cx);
        let subscriptions = vec![
            cx.subscribe(&session, |this, _, event: &SessionEvent, cx| match *event {
                SessionEvent::Closed(key) if this.key == Some(key) => {
                    this.key = None;
                    this.asked.clear();
                    this.reset(cx);
                }
                // Without a question the tab follows the function.
                SessionEvent::Navigated(_) | SessionEvent::Activated(_) if this.asked.is_empty() => this.follow(cx),
                _ => cx.notify(),
            }),
            cx.observe(&learn, |_, _, cx| cx.notify()),
        ];
        let id = session.entity_id();
        let me = cx.entity().downgrade();
        cx.default_global::<Views>().0.insert(id, me);
        let mut this = Self {
            session,
            learn,
            key: None,
            asked: Vec::new(),
            inside: Inside::default(),
            passed: Listing::default(),
            passed_for: None,
            uses: Listing::default(),
            callers_of: HashMap::new(),
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.follow(cx);
        this
    }

    /// With no question asked: what the callers of the function in front
    /// pass as its first parameter.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(active) = Active::of(&self.session, cx) else {
            return;
        };
        let Some(function) = active.place.function else {
            return;
        };
        if self.key == Some(active.key) && self.passed_for.is_some_and(|(at, _)| at == function) {
            return;
        }
        self.key = Some(active.key);
        self.reset(cx);
        self.fetch_passed(function, 1, 0, cx);
    }

    fn ask(&mut self, key: BinaryKey, ask: Ask, fresh: bool, cx: &mut Context<Self>) {
        if self.key != Some(key) || fresh {
            self.asked.clear();
        }
        self.key = Some(key);
        if self.asked.last() != Some(&ask) {
            self.asked.push(ask);
        }
        self.run(cx);
    }

    /// Ask the question in front again.
    fn run(&mut self, cx: &mut Context<Self>) {
        self.reset(cx);
        let Some(ask) = self.asked.last().cloned() else {
            self.follow(cx);
            return;
        };
        match ask.question {
            FlowQuestion::Origin { .. } => self.fetch_origin(ask.question, cx),
            FlowQuestion::Callers { function, arg } => self.fetch_passed(function, arg, 0, cx),
            FlowQuestion::Uses { .. } => self.fetch_uses(ask.question, 0, cx),
        }
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.tasks.clear();
        self.inside = Inside::default();
        self.passed = Listing::default();
        self.passed_for = None;
        self.uses = Listing::default();
        cx.notify();
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if self.asked.len() > 1 {
            self.asked.pop();
            self.run(cx);
        }
    }

    fn active(&self, cx: &App) -> Option<Active> {
        Active::of(&self.session, cx).filter(|active| Some(active.key) == self.key)
    }

    fn fetch_origin(&mut self, question: FlowQuestion, cx: &mut Context<Self>) {
        let Some(active) = self.active(cx) else {
            return;
        };
        let arguments = question.arguments(&active.binary(), 0);
        let asked = self.asked.len();
        self.inside.fetch = Fetch::Loading;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let waiting = move |this: &mut Self, preparing, cx: &mut Context<Self>| {
                if this.asked.len() == asked {
                    this.inside.fetch = Fetch::Waiting(preparing);
                    cx.notify();
                }
            };
            let reply = call(&this, cx, &active.client, question.tool(), arguments, waiting).await;
            let _ = this.update(cx, |this, cx| {
                if this.asked.len() != asked {
                    return;
                }
                match reply {
                    Ok(reply) => {
                        let origin = Origin::parse(&reply);
                        // A parameter: what the callers pass for it.
                        let parameter = origin.sources.iter().find_map(|source| source.parameter());
                        if let (Some(function), Some(arg)) = (origin.function, parameter) {
                            this.fetch_passed(function, arg, 0, cx);
                        }
                        this.inside = Inside { origin: Some(origin), fetch: Fetch::Done };
                    }
                    Err(message) => this.inside.fetch = Fetch::Failed(message),
                }
                cx.notify();
            });
        }));
    }

    fn fetch_passed(&mut self, function: u64, arg: u32, offset: usize, cx: &mut Context<Self>) {
        let Some(active) = self.active(cx) else {
            return;
        };
        let arguments = FlowQuestion::Callers { function, arg }.arguments(&active.binary(), offset);
        self.passed_for = Some((function, arg));
        self.passed.fetch = Fetch::Loading;
        let asked = (self.asked.len(), function, arg);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let still = move |this: &Self| (this.asked.len(), this.passed_for) == (asked.0, Some((asked.1, asked.2)));
            let waiting = move |this: &mut Self, preparing, cx: &mut Context<Self>| {
                if still(this) {
                    this.passed.fetch = Fetch::Waiting(preparing);
                    cx.notify();
                }
            };
            let reply = call(&this, cx, &active.client, "caller_args", arguments, waiting).await;
            let _ = this.update(cx, |this, cx| {
                if !still(this) {
                    return;
                }
                match reply {
                    Ok(reply) => {
                        let page = PassedPage::parse(&reply);
                        let expand: Vec<(u64, u32)> = page
                            .rows
                            .iter()
                            .filter_map(|row| Some((row.caller?, row.sources.iter().find_map(|source| source.parameter())?)))
                            .collect();
                        this.passed.receive(
                            offset,
                            Page {
                                rows: page.rows,
                                status: page.status,
                                total: page.total,
                                next: page.next_offset,
                                note: page.message,
                                reasons: Vec::new(),
                            },
                        );
                        for (caller, arg) in expand {
                            this.count_callers(caller, arg, cx);
                        }
                    }
                    Err(message) => this.passed.fetch = Fetch::Failed(message),
                }
                cx.notify();
            });
        }));
    }

    /// How many call sites pass `caller`'s parameter `arg`: one row of
    /// `caller_args` and its total.
    fn count_callers(&mut self, caller: u64, arg: u32, cx: &mut Context<Self>) {
        if self.callers_of.contains_key(&(caller, arg)) {
            return;
        }
        let Some(active) = self.active(cx) else {
            return;
        };
        let mut arguments = FlowQuestion::Callers { function: caller, arg }.arguments(&active.binary(), 0);
        arguments["limit"] = 1.into();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let reply = call(&this, cx, &active.client, "caller_args", arguments, |_, _, _| {}).await;
            let total = reply.ok().map(|reply| PassedPage::parse(&reply)).and_then(|page| page.total.or(Some(page.rows.len())));
            let _ = this.update(cx, |this, cx| {
                if let Some(total) = total {
                    this.callers_of.insert((caller, arg), total);
                    cx.notify();
                }
            });
        }));
    }

    fn fetch_uses(&mut self, question: FlowQuestion, offset: usize, cx: &mut Context<Self>) {
        let Some(active) = self.active(cx) else {
            return;
        };
        let arguments = question.arguments(&active.binary(), offset);
        let asked = self.asked.len();
        self.uses.fetch = Fetch::Loading;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let waiting = move |this: &mut Self, preparing, cx: &mut Context<Self>| {
                if this.asked.len() == asked {
                    this.uses.fetch = Fetch::Waiting(preparing);
                    cx.notify();
                }
            };
            let reply = call(&this, cx, &active.client, question.tool(), arguments, waiting).await;
            let _ = this.update(cx, |this, cx| {
                if this.asked.len() != asked {
                    return;
                }
                match reply {
                    Ok(reply) => {
                        let page = FlowPage::parse(&question, &reply);
                        this.uses.receive(
                            offset,
                            Page {
                                rows: page.rows,
                                status: page.status,
                                total: page.total,
                                next: page.next_offset,
                                note: page.message,
                                reasons: page.partial_reasons,
                            },
                        );
                    }
                    Err(message) => this.uses.fetch = Fetch::Failed(message),
                }
                cx.notify();
            });
        }));
    }

    fn go(&mut self, place: Place, cx: &mut Context<Self>) {
        if let Some(key) = self.key {
            self.session.update(cx, |session, cx| session.navigate(key, place, cx));
        }
    }

    /// The question line: the arrow (back, when there is an earlier
    /// question), the question and where it is asked.
    fn question(&self, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let ask = self.asked.last();
        let place = self.session.read(cx).active().and_then(|binary| binary.place.clone()).unwrap_or_default();
        let (title, context) = match ask {
            Some(ask) => (question_text(ask), ask.context.clone().map(String::from).or_else(|| ask_at(&ask.question))),
            None => (
                format!("What do callers pass as its {} parameter?", ordinal(self.passed_for.map_or(1, |(_, arg)| arg))),
                place.name.map(|name| name.to_string()),
            ),
        };
        let can_go_back = self.asked.len() > 1;
        h_flex()
            .id("binary-flow-question")
            .flex_none()
            .w_full()
            .gap(px(8.))
            .pb(px(4.))
            .items_center()
            .child(
                div()
                    .id("binary-flow-back")
                    .flex_none()
                    .child(Icon::new(IconName::CornerUpLeft).size(px(14.)).text_color(t.text_secondary))
                    .when(can_go_back, |this| this.cursor_pointer().on_click(cx.listener(|this, _, _, cx| this.back(cx)))),
            )
            .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).whitespace_nowrap().child(title))
            .when_some(context, |this, context| {
                this.child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(context))
            })
    }

    /// "in this function" and the sentence of each source.
    fn inside(&self, t: &Tokens, cx: &App) -> Vec<Div> {
        let Some(ask) = self.asked.last() else {
            return Vec::new();
        };
        let line = |text: String, quiet: bool| {
            h_flex()
                .flex_none()
                .w_full()
                .gap(px(8.))
                .pt(px(2.))
                .pb(px(6.))
                .px(px(8.))
                .items_center()
                .child(rows::tag("in this function", t))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(if quiet { t.text_muted } else { t.text_secondary })
                        .child(text),
                )
        };
        match (&self.inside.origin, &self.inside.fetch) {
            (Some(origin), _) => {
                let subject = subject_text(ask);
                let active = self.session.read(cx).active();
                let place = active.and_then(|binary| binary.place.as_ref()?.name.clone()).map(String::from);
                // The name given to it (detect_encoding), as the C says it.
                let given = active.map(|binary| binary.key).zip(origin.function).and_then(|(key, entry)| {
                    crate::binary::learn::existing(&self.session, cx)?.read(cx).given_name(key, entry).map(String::from)
                });
                let function = given
                    .or_else(|| origin.function_name.clone())
                    .or(place)
                    .or_else(|| origin.function.map(|entry| format!("sub_{entry:x}")))
                    .unwrap_or_else(|| "the function".to_owned());
                if origin.sources.is_empty() {
                    return vec![line(origin.message.clone().unwrap_or_else(|| format!("Dove found no source for {subject}.")), true)];
                }
                origin.sources.iter().map(|source| line(source.sentence(&subject, &function, origin.function), false)).collect()
            }
            (None, Fetch::Failed(message)) => vec![line(message.to_string(), true)],
            (None, fetch) if fetch.busy() => vec![line(fetch.waiting_label().unwrap_or_default().to_string(), true)],
            _ => Vec::new(),
        }
    }

    /// A caller's row: the call, the caller, what it passes, where that
    /// comes from, and Follow or Expand.
    fn passed_row(&self, ix: usize, row: &Passed, at: Option<u64>, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let key = self.key.unwrap_or_default();
        let name = row.caller_name.clone().or_else(|| row.caller.map(|caller| format!("sub_{caller:x}"))).unwrap_or_default();
        let named = !rows::is_generated(&name);
        let learn = self.learn.read(cx);
        let pencil = match row.caller {
            Some(caller) if learn.renamed(key, &learn::Token::Function(caller)).is_some() => Pencil::Agent,
            Some(caller) if learn.renamed_by_you(key, caller) => Pencil::Yours,
            _ => Pencil::None,
        };
        let parameter = row.sources.iter().find_map(|source| source.parameter());
        let follow = row.sources.iter().find_map(|source| source.follow());
        let mut description = row.describe();
        if let (Some(arg), Some(caller)) = (parameter, row.caller)
            && let Some(count) = self.callers_of.get(&(caller, arg))
        {
            description.push_str(&match count {
                1 => " · 1 caller".to_owned(),
                n => format!(" · {n} callers"),
            });
        }
        let expression = excerpt::plain(&row.expression);
        let caller = row.caller;
        let site = row.site;
        let place = Place { function: caller, address: Some(site), name: Some(name.clone().into()) };
        let action = match (parameter, follow) {
            (Some(arg), _) => caller.map(|caller| ("Expand", Action::Expand(caller, arg, name.clone()))),
            (None, Some(follow)) => {
                Some(("Follow", Action::Follow(Place { function: caller, address: Some(follow), name: Some(name.clone().into()) })))
            }
            _ => None,
        };
        rows::row(("binary-flow-site", ix), at == Some(site), t)
            .h(px(ROW_H))
            .child(rows::site_cell(site, t))
            .child(rows::function_cell(name.clone().into(), named, pencil, CALLER_W, t))
            .child(
                div()
                    .flex_none()
                    .w(px(EXPRESSION_W))
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .text_color(t.code_text)
                    .child(rows::excerpt_text(&expression, |_, _| false, t)),
            )
            .child(Icon::new(IconName::MoveRight).size(px(13.)).flex_none().text_color(t.text_faint))
            .child(div().flex_none().w(px(8.)))
            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_secondary).child(description))
            .child(div().flex_1())
            .when_some(action, |this, (label, action)| {
                this.child(
                    div()
                        .id(("binary-flow-action", ix))
                        .flex_none()
                        .pl(px(8.))
                        .text_size(px(11.5))
                        .text_color(t.link)
                        .cursor_pointer()
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            match action.clone() {
                                Action::Follow(place) => this.go(place, cx),
                                Action::Expand(caller, arg, name) => {
                                    let ask = Ask {
                                        question: FlowQuestion::Callers { function: caller, arg },
                                        subject: Some(format!("{name}'s {} parameter", ordinal(arg)).into()),
                                        context: Some(format!("passed on by {name}").into()),
                                    };
                                    if let Some(key) = this.key {
                                        this.ask(key, ask, false, cx);
                                    }
                                }
                            }
                        })),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| this.go(place.clone(), cx)))
            .into_any_element()
    }

    /// A use of `value_uses`: where, in which function, how it is used.
    fn use_row(&self, ix: usize, row: &FlowRow, at: Option<u64>, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let site = row.site?;
        let name = row.function_label().unwrap_or_default();
        let place = Place { function: row.function, address: Some(site), name: Some(name.clone().into()) };
        let what = if row.value.is_empty() { row.kind_label() } else { format!("{} {}", row.kind_label().to_lowercase(), row.value) };
        Some(
            rows::row(("binary-flow-use", ix), at == Some(site), t)
                .h(px(ROW_H))
                .child(rows::site_cell(site, t))
                .child(rows::function_cell(name.clone().into(), !rows::is_generated(&name), Pencil::None, CALLER_W, t))
                .child(Icon::new(IconName::MoveRight).size(px(13.)).flex_none().text_color(t.text_faint))
                .child(div().flex_none().w(px(8.)))
                .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_secondary).child(what))
                .on_click(cx.listener(move |this, _, _, cx| this.go(place.clone(), cx)))
                .into_any_element(),
        )
    }
}

/// What a Follow or Expand does.
#[derive(Clone, Debug)]
enum Action {
    Follow(Place),
    Expand(u64, u32, String),
}

/// What is asked about, in words: the subject given, else the question's.
fn subject_text(ask: &Ask) -> String {
    if let Some(subject) = &ask.subject {
        return subject.to_string();
    }
    match &ask.question {
        FlowQuestion::Origin { what, .. } => match what {
            What::Register(name) => name.clone(),
            What::Arg(n) => format!("the {} argument", ordinal(*n)),
            What::Target => "the call's target".to_owned(),
            What::Return => "the returned value".to_owned(),
            What::Store => "the stored value".to_owned(),
            What::StoreAddress => "the store's address".to_owned(),
        },
        FlowQuestion::Uses { what, .. } => match what.strip_prefix("param:") {
            Some(n) => format!("the {} parameter", ordinal(n.parse().unwrap_or(1))),
            None => "the result".to_owned(),
        },
        FlowQuestion::Callers { arg, .. } => format!("the {} parameter", ordinal(*arg)),
    }
}

/// The question as the tab asks it.
fn question_text(ask: &Ask) -> String {
    let subject = subject_text(ask);
    match &ask.question {
        FlowQuestion::Origin { .. } => format!("Where does {subject} come from?"),
        FlowQuestion::Uses { .. } => format!("Where does {subject} go?"),
        FlowQuestion::Callers { .. } => format!("What do callers pass as {subject}?"),
    }
}

/// Where a question is asked, when the asker said nothing: `at 0x…`.
fn ask_at(question: &FlowQuestion) -> Option<String> {
    match question {
        FlowQuestion::Origin { at, .. } | FlowQuestion::Uses { at, .. } => Some(format!("at {}", hex(*at))),
        FlowQuestion::Callers { .. } => None,
    }
}

impl Render for FlowView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if let Some(state) = super::binary_state("binary-flow-state", &self.session, &t, cx) {
            return state.into_any_element();
        }
        if self.asked.is_empty() && self.passed_for.is_none() {
            return super::empty_state(
                "binary-flow-state",
                IconName::Workflow,
                "Nothing to trace".into(),
                "Right-click a value in the code and pick where it comes from.".into(),
                &t,
            )
            .into_any_element();
        }
        let at = self.session.read(cx).active().and_then(|binary| binary.place.as_ref()?.address);
        let question = self.question(&t, cx);
        let inside = self.inside(&t, cx);
        let uses_question = matches!(self.asked.last().map(|ask| &ask.question), Some(FlowQuestion::Uses { .. }));
        let mut body =
            v_flex().id("binary-flow").size_full().py(px(8.)).px(px(16.)).gap(px(3.)).overflow_y_scroll().child(question).children(inside);
        if uses_question {
            let count = (!self.uses.rows.is_empty() || self.uses.finished()).then(|| self.uses.count().to_string());
            let uses: Vec<AnyElement> =
                self.uses.rows.clone().iter().enumerate().filter_map(|(ix, row)| self.use_row(ix, row, at, &t, cx)).collect();
            body = body
                .child(rows::head("Where it goes", count, &t))
                .children(uses)
                .when(self.uses.rows.is_empty(), |this| this.child(list_state(&self.uses, "Dove found no use of it.", &t)));
        } else if self.passed_for.is_some() {
            let count = (!self.passed.rows.is_empty() || self.passed.finished()).then(|| self.passed.count().to_string());
            let passed: Vec<AnyElement> =
                self.passed.rows.clone().iter().enumerate().map(|(ix, row)| self.passed_row(ix, row, at, &t, cx)).collect();
            let more = self.passed.next.zip(self.passed_for);
            body = body
                .child(rows::head("Values passed by callers", count, &t))
                .children(passed)
                .when(self.passed.rows.is_empty(), |this| this.child(list_state(&self.passed, "Dove found no direct call to it.", &t)))
                .when_some(more, |this, (next, (function, arg))| {
                    let busy = self.passed.fetch.busy();
                    this.child(
                        rows::row("binary-flow-more", false, &t)
                            .text_size(px(11.5))
                            .text_color(if busy { t.text_muted } else { t.link })
                            .child(if busy { "Reading…" } else { "Show more" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.passed.fetch.busy() {
                                    this.fetch_passed(function, arg, next, cx);
                                }
                            })),
                    )
                });
        }
        body.child(
            rows::hint("binary-flow-hint", "Data flow is inferred from the code. Each step names the instruction it came from.", None, &t)
                .pt(px(8.)),
        )
        .into_any_element()
    }
}

/// A list's line while it has no rows.
fn list_state<R>(listing: &Listing<R>, empty: &str, t: &Tokens) -> Div {
    match &listing.fetch {
        Fetch::Failed(message) => rows::quiet(message.clone(), t).text_color(t.error_text),
        Fetch::Done => rows::quiet(listing.note.clone().unwrap_or_else(|| empty.to_owned().into()), t),
        Fetch::Idle => rows::quiet("", t),
        fetch => rows::quiet(fetch.waiting_label().unwrap_or_default(), t),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn questions_read_as_the_design_asks_them() {
        let origin = Ask { question: FlowQuestion::Origin { at: 0x1000, what: What::Arg(1) }, subject: Some("rcx".into()), context: None };
        assert_eq!(question_text(&origin), "Where does rcx come from?");
        assert_eq!(ask_at(&origin.question).as_deref(), Some("at 0x1000"));
        let bare = Ask { subject: None, ..origin };
        assert_eq!(question_text(&bare), "Where does the first argument come from?");
        let uses = Ask { question: FlowQuestion::Uses { at: 0x1000, what: "param:2".into() }, subject: None, context: None };
        assert_eq!(question_text(&uses), "Where does the second parameter go?");
        let callers = Ask { question: FlowQuestion::Callers { function: 0x1000, arg: 3 }, subject: None, context: None };
        assert_eq!(question_text(&callers), "What do callers pass as the third parameter?");
    }
}
