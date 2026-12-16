//! A function's diagnostics (the ⋯ menu's "Diagnostics N", state 22):
//! what the decompiler could not work out in its C, each with the
//! instruction it is about. Clicking an address shows it in the function.

use std::rc::Rc;

use dove_binary::wire::{
    self,
    ir::{self, Diagnostics},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Crumb, Document, DocumentId, DocumentView, Kind};
use crate::{
    binary::session::{BinaryKey, BinarySession, Page, Place, SessionEvent, Shown, Stop},
    pages::binary::{code::fetch, empty_state, menu},
    theme::{Tokens, tokens},
};

pub const KIND: Kind = Kind { name: "diagnostics", open };

fn open(id: &DocumentId, session: &Entity<BinarySession>, _: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let address = wire::resolve::number(&id.key)?;
    let doc = cx.new(|cx| DiagnosticsDocument::new(session.clone(), id.binary, address, cx));
    Some(Rc::new(doc))
}

enum State {
    Loading,
    Ready(Diagnostics),
    Failed(SharedString),
}

pub struct DiagnosticsDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    address: u64,
    name: Option<SharedString>,
    state: State,
    focus_handle: FocusHandle,
    _task: Option<Task<()>>,
    _subscription: Subscription,
}

impl DiagnosticsDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, address: u64, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| {
            if *event == SessionEvent::Ready(key) && matches!(this.state, State::Loading) && this._task.is_none() {
                this.load(cx);
            }
        });
        let name = session
            .read(cx)
            .get(key)
            .and_then(|binary| binary.place.as_ref().filter(|place| place.function == Some(address))?.name.clone());
        let mut this = Self {
            session,
            key,
            address,
            name,
            state: State::Loading,
            focus_handle: cx.focus_handle(),
            _task: None,
            _subscription: subscription,
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some((client, binary_id)) = menu::engine(&self.session, self.key, cx) else { return };
        self.state = State::Loading;
        let cached = menu::pin(&self.session, self.key, self.address, cx);
        let address = self.address;
        let executor = cx.background_executor().clone();
        self._task = Some(cx.spawn(async move |this, cx| {
            let pin = match cached {
                Some(pin) => Ok(pin),
                None => menu::fetch_pin(&client, &binary_id, address, wire::common::PREPARE_BUDGET_MS, &executor).await,
            };
            let state = match pin {
                Ok(pin) => {
                    let name = pin.name.clone().map(|name| SharedString::from(wire::text::label(&name)));
                    let _ = this.update(cx, |this, _| this.name = this.name.clone().or(name));
                    let mut all: Option<Diagnostics> = None;
                    let mut offset = 0;
                    loop {
                        let arguments = ir::diagnostics_arguments(&pin.binary_id, address, &pin.artifact_id, offset);
                        match fetch::call(&client, "read_decompilation_diagnostics", arguments, &executor, |_| {}).await {
                            Ok(reply) => {
                                let page = Diagnostics::parse(&reply);
                                let next = page.next_offset.filter(|next| *next > offset);
                                match all.as_mut() {
                                    Some(all) => all.append(page),
                                    None => all = Some(page),
                                }
                                match next {
                                    Some(next) => offset = next,
                                    None => break State::Ready(all.unwrap_or_default()),
                                }
                            }
                            Err(message) => break State::Failed(message),
                        }
                    }
                }
                Err(message) => State::Failed(message),
            };
            let _ = this.update(cx, |this, cx| {
                this.state = state;
                this._task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn name(&self) -> SharedString {
        self.name.clone().unwrap_or_else(|| format!("sub_{:x}", self.address).into())
    }

    fn render_list(&self, diagnostics: &Diagnostics, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let rows = diagnostics.unknowns.iter().enumerate().map(|(ix, unknown)| {
            let at = unknown.address;
            h_flex()
                .id(("binary-diagnostic", ix))
                .w_full()
                .min_h(px(26.))
                .gap(px(12.))
                .px(px(16.))
                .py(px(4.))
                .border_b_1()
                .border_color(t.veil(0x0f))
                .child(
                    div()
                        .flex_none()
                        .w(px(120.))
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .text_color(if at.is_some() { t.blue } else { t.text_faint })
                        .when(at.is_some(), |address| address.cursor_pointer().hover(|address| address.underline()))
                        .child(at.map_or_else(|| "\u{2014}".to_owned(), wire::hex)),
                )
                .child(div().min_w_0().text_size(px(12.5)).text_color(t.text).child(unknown.reason.clone()))
                .when_some(at, |row, at| row.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.show(at, cx))))
        });
        let omitted = (diagnostics.omitted > 0).then(|| {
            div()
                .px(px(16.))
                .py(px(8.))
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(format!("{} more the engine counted but didn't list.", diagnostics.omitted))
        });
        v_flex().w_full().children(rows).children(omitted)
    }

    /// Show `address` in its function.
    fn show(&self, address: u64, cx: &mut Context<Self>) {
        let (key, function, name) = (self.key, self.address, self.name.clone());
        self.session.update(cx, |session, cx| session.navigate(key, Place { function: Some(function), address: Some(address), name }, cx));
    }
}

impl Focusable for DiagnosticsDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for DiagnosticsDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId { binary: self.key, kind: KIND.name, key: wire::hex(self.address).into() }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::TriangleAlert
    }

    fn title(&self, _: &App) -> SharedString {
        format!("{} \u{b7} Diagnostics", self.name()).into()
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text(self.name()), Crumb::text("Diagnostics")]
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(Page { kind: KIND.name, key: wire::hex(self.address).into() })
    }

    fn shown(&self, cx: &App) -> Shown {
        let count = match &self.state {
            State::Ready(diagnostics) => Some(SharedString::from(format!("{} diagnostics", diagnostics.count))),
            _ => None,
        };
        Shown {
            binary: Some(self.key),
            kind: KIND.name,
            title: self.title(cx),
            status: count.into_iter().chain([SharedString::from(wire::hex(self.address))]).collect(),
            ..Shown::default()
        }
    }
}

impl Render for DiagnosticsDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = match &self.state {
            State::Loading => fetch::progress("binary-diagnostics-loading", "Reading the diagnostics".into(), None, &t).into_any_element(),
            State::Failed(message) => fetch::failure(
                "binary-diagnostics-failed",
                "The diagnostics didn't load".into(),
                message.clone(),
                cx.listener(|this, _, _, cx| this.load(cx)),
                &t,
            )
            .into_any_element(),
            State::Ready(diagnostics) if diagnostics.unknowns.is_empty() && diagnostics.count == 0 => empty_state(
                "binary-diagnostics-none",
                IconName::TriangleAlert,
                "No diagnostics".into(),
                "The decompiler worked out everything in this function's C.".into(),
                &t,
            )
            .into_any_element(),
            State::Ready(diagnostics) => {
                let diagnostics = diagnostics.clone();
                div()
                    .id("binary-diagnostics-list")
                    .size_full()
                    .overflow_y_scroll()
                    .child(self.render_list(&diagnostics, &t, cx))
                    .into_any_element()
            }
        };
        div().id("binary-diagnostics-document").track_focus(&self.focus_handle).size_full().child(body)
    }
}
