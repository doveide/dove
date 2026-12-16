//! The decompiled code of the functions the References and Flow panes list
//! a site in, read once per function and kept for a while: each row's
//! excerpt is the line holding its site ([`excerpt::at_site`]), and the
//! decompiler's class facts say which calls go through a vtable slot.
//!
//! Functions are read a few at a time, in the order the rows ask, so a
//! long list does not decompile every caller at once.

use std::{
    collections::{HashMap, VecDeque},
    rc::Rc,
    time::Duration,
};

use dove_binary::wire::{
    BinaryRef,
    decompile::{Decompile, PseudoLine, Step},
    excerpt::{self, Excerpt},
    slots::{self, VirtualCall},
};
use gpui_kit::*;

use crate::binary::session::{BinaryKey, BinarySession, SessionEvent};

/// Functions read at the same time.
const AT_ONCE: usize = 3;
/// Functions kept, the least recently read dropped first.
const KEPT: usize = 96;
/// Pages read of one function, at most.
const MAX_PAGES: usize = 64;
/// Retries while the engine prepares or is busy, at most.
const MAX_WAITS: usize = 240;

/// One function's code, as far as the panes need it.
pub(crate) struct Decompiled {
    pub lines: Vec<PseudoLine>,
    pub calls: Vec<VirtualCall>,
}

pub(crate) enum CodeState {
    Queued,
    Loading,
    Ready(Rc<Decompiled>),
    Failed,
}

/// A row's excerpt: still reading, the line, or no line holds the site.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ExcerptState {
    Reading,
    Ready(Excerpt),
    None,
}

type FunctionKey = (BinaryKey, u64);

pub(crate) struct FunctionCode {
    session: Entity<BinarySession>,
    states: HashMap<FunctionKey, CodeState>,
    /// Read order, oldest first, for dropping.
    order: VecDeque<FunctionKey>,
    queue: VecDeque<FunctionKey>,
    running: usize,
    _subscription: Subscription,
}

impl FunctionCode {
    pub(crate) fn new(session: Entity<BinarySession>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&session, |this, _, event: &SessionEvent, _| {
            if let SessionEvent::Closed(key) = *event {
                this.states.retain(|(at, _), _| *at != key);
                this.order.retain(|(at, _)| *at != key);
                this.queue.retain(|(at, _)| *at != key);
            }
        });
        Self { session, states: HashMap::new(), order: VecDeque::new(), queue: VecDeque::new(), running: 0, _subscription: subscription }
    }

    /// Read `function` of `key` unless it is read or on its way.
    pub(crate) fn want(&mut self, key: BinaryKey, function: u64, cx: &mut Context<Self>) {
        let at = (key, function);
        if self.states.contains_key(&at) {
            return;
        }
        self.states.insert(at, CodeState::Queued);
        self.queue.push_back(at);
        self.pump(cx);
    }

    pub(crate) fn state(&self, key: BinaryKey, function: u64) -> Option<&CodeState> {
        self.states.get(&(key, function))
    }

    pub(crate) fn decompiled(&self, key: BinaryKey, function: u64) -> Option<Rc<Decompiled>> {
        match self.states.get(&(key, function))? {
            CodeState::Ready(code) => Some(code.clone()),
            _ => None,
        }
    }

    /// The excerpt of `site` in `function`; `names` is what it refers to
    /// (a string, a callee), for a site no line cites itself.
    pub(crate) fn excerpt(&self, key: BinaryKey, function: u64, site: u64, names: Option<u64>) -> ExcerptState {
        match self.states.get(&(key, function)) {
            Some(CodeState::Ready(code)) => excerpt::at_site(&code.lines, site, names).map_or(ExcerptState::None, ExcerptState::Ready),
            Some(CodeState::Failed) => ExcerptState::None,
            _ => ExcerptState::Reading,
        }
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.running < AT_ONCE {
            let Some(at) = self.queue.pop_front() else {
                return;
            };
            let Some((client, binary)) =
                self.session.read(cx).get(at.0).and_then(|binary| Some((binary.client.clone()?, binary.reference()?)))
            else {
                self.states.remove(&at);
                continue;
            };
            self.states.insert(at, CodeState::Loading);
            self.running += 1;
            cx.spawn(async move |this, cx| {
                let code = read(client, binary, at.1, cx).await;
                let _ = this.update(cx, |this, cx| {
                    this.running -= 1;
                    if let Some(state) = this.states.get_mut(&at) {
                        *state = code.map_or(CodeState::Failed, |code| CodeState::Ready(Rc::new(code)));
                        this.order.push_back(at);
                        while this.order.len() > KEPT {
                            if let Some(old) = this.order.pop_front() {
                                this.states.remove(&old);
                            }
                        }
                    }
                    this.pump(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }
}

/// Every page of `function`'s pseudocode with token evidence, and the
/// virtual calls the decompiler resolved on them.
async fn read(client: dove_binary::Client, binary: BinaryRef, function: u64, cx: &mut AsyncApp) -> Option<Decompiled> {
    let mut request = Decompile::new(binary, function);
    let mut lines = Vec::new();
    let mut calls = Vec::new();
    let (mut pages, mut waits) = (0, 0);
    loop {
        let (asking, arguments) = (client.clone(), request.arguments());
        let reply = cx.background_executor().spawn(async move { asking.call("decompile", arguments).await }).await;
        if let Ok(reply) = &reply {
            calls.extend(slots::virtual_calls(reply));
        }
        match request.read(reply) {
            Step::Page(page) => {
                pages += 1;
                let next = request.next_page(&page);
                lines.extend(page.lines);
                match next {
                    Some(next) if pages < MAX_PAGES => request = next,
                    _ => break,
                }
            }
            Step::Again { after_ms, .. } => {
                waits += 1;
                if waits > MAX_WAITS {
                    return None;
                }
                cx.background_executor().timer(Duration::from_millis(after_ms.clamp(50, 1000))).await;
            }
            Step::Failed(_) => return None,
        }
    }
    calls.sort_by_key(|call| call.site);
    calls.dedup_by_key(|call| call.site);
    Some(Decompiled { lines, calls })
}
