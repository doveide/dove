//! An encrypted volume asking for its key (state 04): an IPSW's restore or
//! system volume in Apple Encrypted Archive. The key the user types goes
//! with one request (`aea_dmg_volume`) and nowhere else: it isn't saved,
//! logged or looked up.

use std::rc::Rc;

use dove_binary::wire::firmware::{self, Aea, Opened};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Kind, PageKey, contents::call, parts};
use crate::{
    binary::session::{BinaryKey, BinarySession, Page, Shown, Stop},
    pages::binary::document::{Crumb, Document, DocumentId, DocumentView, Kind as DocumentKind},
    theme::tokens,
};

pub const KIND: DocumentKind = DocumentKind { name: Kind::Locked.name(), open };

fn open(id: &DocumentId, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let PageKey::Locked { member, path } = PageKey::decode(&id.key)? else {
        return None;
    };
    let doc = cx.new(|cx| LockedDocument::new(session.clone(), id.binary, member, path, window, cx));
    Some(Rc::new(doc))
}

pub struct LockedDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    member: usize,
    path: String,
    /// "Restore volume", "System volume".
    name: SharedString,
    aea: Option<Result<Aea, SharedString>>,
    input: Entity<InputState>,
    error: Option<SharedString>,
    opening: bool,
    focus_handle: FocusHandle,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl LockedDocument {
    fn new(
        session: Entity<BinarySession>,
        key: BinaryKey,
        member: usize,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let subscriptions = vec![cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.submit(window, cx),
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            _ => {}
        })];
        let restore = super::contents_if_open(&session, key, cx)
            .and_then(|contents| {
                contents
                    .read(cx)
                    .components()
                    .and_then(|parts| parts.components.iter().find(|part| part.index == member).map(|part| part.is_restore_volume()))
            })
            .unwrap_or(true);
        let mut this = Self {
            session,
            key,
            member,
            path,
            name: if restore { "Restore volume".into() } else { "System volume".into() },
            aea: None,
            input,
            error: None,
            opening: false,
            focus_handle: cx.focus_handle(),
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.inspect(cx);
        this
    }

    fn reference(&self, cx: &App) -> Option<(dove_binary::Client, String)> {
        let binary = self.session.read(cx).get(self.key)?;
        Some((binary.client.clone()?, binary.binary_id.clone()?))
    }

    /// What the archive's header says (its profile), no key involved.
    fn inspect(&mut self, cx: &mut Context<Self>) {
        let Some((client, id)) = self.reference(cx) else {
            return;
        };
        let arguments = firmware::aea_inspect_arguments(&id, &self.path, None);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let aea = call(&client, "apple_platform", arguments).await.and_then(|reply| Aea::parse(&reply));
            let _ = this.update(cx, |this, cx| {
                this.aea = Some(aea.map_err(SharedString::from));
                cx.notify();
            });
        }));
    }

    /// Open the volume with the typed key; the field empties either way.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening {
            return;
        }
        let typed = self.input.read(cx).value().to_string();
        let key = match firmware::normalize_key(&typed) {
            Ok(key) => key,
            Err(message) => {
                self.error = Some(message.into());
                cx.notify();
                return;
            }
        };
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        let Some((client, id)) = self.reference(cx) else {
            return;
        };
        self.opening = true;
        self.error = None;
        cx.notify();
        let arguments = firmware::aea_volume_arguments(&id, &self.path, &key);
        drop(key);
        let (session, parent, name) = (self.session.clone(), self.key, self.name.to_string());
        self.tasks.push(cx.spawn(async move |this, cx| {
            let opened = match client.call("apple_platform", arguments).await {
                Ok(reply) => Opened::parse(&reply),
                // A wrong key is a failure document: read its reason.
                Err(dove_binary::CallError::Failed(document)) => Opened::parse(&document),
                Err(error) => Opened::Failed(crate::binary::session::call_message(&error)),
            };
            let _ = this.update(cx, |this, cx| {
                this.opening = false;
                match opened {
                    Opened::Volume { binary_id } => {
                        session.update(cx, |session, cx| super::contents::open_on_overview(session, parent, binary_id, name, cx));
                    }
                    Opened::WrongKey(_) => this.error = Some("That key doesn't open it. Check the key and try again.".into()),
                    Opened::Failed(reason) => this.error = Some(reason.into()),
                }
                cx.notify();
            });
        }));
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        self.error = None;
        self.session.update(cx, |session, cx| session.back(cx));
    }
}

impl Focusable for LockedDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for LockedDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId {
            binary: self.key,
            kind: KIND.name,
            key: PageKey::Locked { member: self.member, path: self.path.clone() }.encode().into(),
        }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::Lock
    }

    fn title(&self, _: &App) -> SharedString {
        self.name.clone()
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text(self.name.clone())]
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(Page { kind: KIND.name, key: PageKey::Locked { member: self.member, path: self.path.clone() }.encode().into() })
    }

    fn shown(&self, _: &App) -> Shown {
        Shown { binary: Some(self.key), kind: KIND.name, title: self.name.clone(), status: vec!["Needs a key".into()], ..Shown::default() }
    }

    /// The key's card alone, nothing to look up (state 4).
    fn bottomless(&self, _: &App) -> bool {
        true
    }
}

impl Render for LockedDocument {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let explanation = match &self.aea {
            None => "Reading the archive's header…".to_owned(),
            Some(Ok(aea)) => aea.explanation(),
            Some(Err(message)) => message.to_string(),
        };
        let title = format!("The {} is encrypted", self.name.to_lowercase());
        let card = parts::card("binary-locked-card", &t)
            .child(parts::notice(IconName::Lock, title, explanation, &t))
            .child(
                parts::field("binary-locked-field", focused, &t)
                    .child(Icon::new(IconName::Key).size(px(11.9)).text_color(t.text_secondary))
                    .child(
                        div().flex_1().font_family(t.mono_font.clone()).child(
                            Input::new(&self.input)
                                .appearance(false)
                                .cleanable(false)
                                .px_0()
                                .py_0()
                                .text_size(px(12.))
                                .text_color(t.text_secondary),
                        ),
                    ),
            )
            .when_some(self.error.clone(), |card, error| card.child(div().text_size(px(11.5)).text_color(t.red).child(error)))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        parts::button("binary-locked-open", "Open", true, &t)
                            .text_color(t.chrome_bg)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    )
                    .child(
                        parts::button("binary-locked-cancel", "Cancel", false, &t)
                            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                    )
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(if self.opening {
                        "Opening…"
                    } else {
                        "The key isn't saved"
                    })),
            );
        div().id("binary-locked").track_focus(&self.focus_handle).size_full().flex().items_center().justify_center().p(px(24.)).child(card)
    }
}
