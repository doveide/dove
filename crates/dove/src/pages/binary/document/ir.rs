//! A function's IR, SSA or HIR (the ⋯ menu's Show IR, Show SSA, Show HIR;
//! state 22): the document the decompiler stored with the function's C,
//! read whole from its pin and shown as readable lines
//! (`dove_binary::wire::ir::render`), numbered like the C.

use std::rc::Rc;

use dove_binary::wire::{
    self,
    ir::{self, Pages, ReadSemantic, Semantic, SemanticPage},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::*;

use super::{Crumb, Document, DocumentId, DocumentView, Kind};
use crate::{
    binary::session::{BinaryKey, BinarySession, Page, SessionEvent, Shown, Stop},
    pages::binary::{
        code::fetch,
        empty_state,
        menu::{self, Pin},
    },
    theme::{Tokens, tokens},
};

pub const KIND: Kind = Kind { name: "semantic", open };

/// Line height and code size: the C view's.
const ROW: f32 = 20.;
const CODE_SIZE: f32 = 12.5;

/// The page key of `semantic` for the function at `address`: `ir@0x…`.
pub fn page_key(semantic: Semantic, address: u64) -> SharedString {
    format!("{}@{}", semantic.name(), wire::hex(address)).into()
}

/// The document and function a page key names.
pub fn parse_key(key: &str) -> Option<(Semantic, u64)> {
    let (name, address) = key.split_once('@')?;
    Some((Semantic::from_name(name)?, wire::resolve::number(address)?))
}

fn open(id: &DocumentId, session: &Entity<BinarySession>, _: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let (semantic, address) = parse_key(&id.key)?;
    let doc = cx.new(|cx| SemanticDocument::new(session.clone(), id.binary, semantic, address, cx));
    Some(Rc::new(doc))
}

enum State {
    Loading,
    Ready(Rc<[SharedString]>),
    /// The pin has no such document (some store no HIR).
    Absent,
    Failed(SharedString),
}

pub struct SemanticDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    semantic: Semantic,
    /// The function's entry.
    address: u64,
    name: Option<SharedString>,
    state: State,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    _task: Option<Task<()>>,
    _subscription: Subscription,
}

impl SemanticDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, semantic: Semantic, address: u64, cx: &mut Context<Self>) -> Self {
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
            semantic,
            address,
            name,
            state: State::Loading,
            scroll: UniformListScrollHandle::new(),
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
        let (semantic, address) = (self.semantic, self.address);
        let executor = cx.background_executor().clone();
        self._task = Some(cx.spawn(async move |this, cx| {
            let pin = match cached {
                Some(pin) => Ok(pin),
                None => menu::fetch_pin(&client, &binary_id, address, wire::common::PREPARE_BUDGET_MS, &executor).await,
            };
            let state = match pin {
                Ok(pin) => {
                    let name = pin.name.clone();
                    let read = read(&client, &pin, address, semantic).await;
                    let state = match read {
                        Ok(document) => {
                            // A large document renders off the window's thread.
                            let lines = executor.spawn(async move { ir::render(&document) }).await;
                            State::Ready(lines.into_iter().map(SharedString::from).collect())
                        }
                        Err(None) => State::Absent,
                        Err(Some(message)) => State::Failed(message),
                    };
                    let _ = this.update(cx, |this, _| this.name = this.name.clone().or(name.map(|name| wire::text::label(&name).into())));
                    state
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

    fn render_rows(&self, range: std::ops::Range<usize>, lines: &[SharedString], t: &Tokens) -> Vec<AnyElement> {
        range
            .filter_map(|ix| {
                let line = lines.get(ix)?.clone();
                let color = if line.starts_with("//") {
                    t.syntax.comment
                } else if line.starts_with("block ") {
                    t.syntax.address
                } else {
                    t.text
                };
                Some(
                    h_flex()
                        .h(px(ROW))
                        .w_full()
                        .child(
                            div()
                                .flex_none()
                                .w(px(46.))
                                .pr(px(12.))
                                .text_right()
                                .text_size(t.line_number_size)
                                .text_color(t.line_number)
                                .child(SharedString::from((ix + 1).to_string())),
                        )
                        .child(div().flex_none().whitespace_nowrap().text_size(px(CODE_SIZE)).text_color(color).child(line))
                        .into_any_element(),
                )
            })
            .collect()
    }
}

/// The whole document `semantic` of the function's pin; `Err(None)` when
/// the pin has none.
async fn read(
    client: &dove_binary::Client,
    pin: &Pin,
    address: u64,
    semantic: Semantic,
) -> Result<serde_json::Value, Option<SharedString>> {
    let mut pages = Pages::default();
    let mut offset = 0;
    loop {
        let request =
            ReadSemantic { binary_id: pin.binary_id.clone(), address, artifact_id: pin.artifact_id.clone(), document: semantic, offset };
        let reply = match client.call("read_semantic_document", request.arguments()).await {
            Ok(reply) => reply,
            Err(error) if ir::is_absent(&error) => return Err(None),
            Err(error) => return Err(Some(wire::text::document(&error.message()).into())),
        };
        let page = SemanticPage::parse(&reply).map_err(|message| Some(SharedString::from(message)))?;
        match pages.push(page).map_err(|message| Some(SharedString::from(message)))? {
            Some(next) => offset = next,
            None => break,
        }
    }
    pages.finish().map_err(|message| Some(message.into()))
}

impl Focusable for SemanticDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for SemanticDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId { binary: self.key, kind: KIND.name, key: page_key(self.semantic, self.address) }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::Layers
    }

    fn title(&self, _: &App) -> SharedString {
        self.title_text()
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text(self.name()), Crumb::text(self.semantic.title())]
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(Page { kind: KIND.name, key: page_key(self.semantic, self.address) })
    }

    fn shown(&self, _: &App) -> Shown {
        Shown {
            binary: Some(self.key),
            kind: KIND.name,
            title: self.title_text(),
            status: vec![self.semantic.title().into(), wire::hex(self.address).into()],
            ..Shown::default()
        }
    }
}

impl SemanticDocument {
    fn title_text(&self) -> SharedString {
        format!("{} \u{b7} {}", self.name(), self.semantic.title()).into()
    }
}

impl Render for SemanticDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = match &self.state {
            State::Loading => fetch::progress("binary-semantic-loading", format!("Reading the {}", self.semantic.title()).into(), None, &t)
                .into_any_element(),
            State::Absent => empty_state(
                "binary-semantic-absent",
                IconName::Layers,
                format!("No {} for this function", self.semantic.title()).into(),
                format!("Its decompilation was saved without an {} document.", self.semantic.title()).into(),
                &t,
            )
            .into_any_element(),
            State::Failed(message) => fetch::failure(
                "binary-semantic-failed",
                format!("The {} didn't load", self.semantic.title()).into(),
                message.clone(),
                cx.listener(|this, _, _, cx| this.load(cx)),
                &t,
            )
            .into_any_element(),
            State::Ready(lines) => {
                let lines = lines.clone();
                uniform_list("binary-semantic-rows", lines.len(), {
                    cx.processor(move |this, range, _, cx| {
                        let t = tokens(cx);
                        this.render_rows(range, &lines, &t)
                    })
                })
                .size_full()
                .py(px(6.))
                .font_family(t.mono_font.clone())
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .track_scroll(&self.scroll)
                .into_any_element()
            }
        };
        div().id("binary-semantic-document").track_focus(&self.focus_handle).size_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn page_keys_name_the_document_and_the_function() {
        let key = page_key(Semantic::Ssa, 0x1_8000_1000);
        assert_eq!(key.as_ref(), "ssa@0x180001000");
        assert_eq!(parse_key(&key), Some((Semantic::Ssa, 0x1_8000_1000)));
        assert_eq!(parse_key("ir@0x10"), Some((Semantic::Ir, 0x10)));
        assert_eq!(parse_key("go@0x10"), None);
        assert_eq!(parse_key("ir"), None);
    }
}
