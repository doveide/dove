//! The Resources bottom tab (frame D1): an Android app's resource table
//! (`resources.arsc`, `android_resources`), one entry a row: its ID, type
//! and name, the configuration it is for, and its value.

use dove_binary::wire::apk::{self, Resource, ResourceTable};
use gpui_kit::component::h_flex;
use gpui_kit::*;

use super::{Contents, contents::call};
use crate::{
    binary::session::{BinaryKey, BinarySession, SessionEvent},
    pages::binary::bottom::{self, Tool},
    theme::tokens,
};

/// The most table rows read (a large app's table has tens of thousands).
const MAX_ROWS: usize = 200_000;

#[derive(Default)]
struct Shown(Vec<(EntityId, BinaryKey, WeakEntity<ResourcesView>)>);

impl Global for Shown {}

/// Add the Resources tab for package `key` (in front when `front`).
pub fn show(session: &Entity<BinarySession>, key: BinaryKey, front: bool, window: &mut Window, cx: &mut App) {
    let there =
        cx.default_global::<Shown>().0.iter().any(|(id, at, view)| *id == session.entity_id() && *at == key && view.upgrade().is_some());
    if there && !front {
        return;
    }
    let Some(contents) = super::contents(session, key, cx) else {
        return;
    };
    if contents.read(cx).layout().is_some_and(|layout| layout.resources.is_none()) {
        return;
    }
    let view = cx.new(|cx| ResourcesView::new(session.clone(), key, contents, cx));
    let shown = cx.default_global::<Shown>();
    shown.0.retain(|(_, _, view)| view.upgrade().is_some());
    shown.0.push((session.entity_id(), key, view.downgrade()));
    bottom::show_tool(session, Tool::Resources, Some(view.into()), window, cx);
    if !front {
        bottom::show_tool(session, Tool::References, None, window, cx);
    }
}

pub struct ResourcesView {
    session: Entity<BinarySession>,
    key: BinaryKey,
    contents: Entity<Contents>,
    table: ResourceTable,
    error: Option<SharedString>,
    done: bool,
    started: bool,
    task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ResourcesView {
    fn new(session: Entity<BinarySession>, key: BinaryKey, contents: Entity<Contents>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(&contents, |this, _, cx| this.start(cx)),
            cx.subscribe(&session, move |_, session, event: &SessionEvent, cx| {
                if *event == SessionEvent::Closed(key) {
                    let session = session.clone();
                    cx.defer(move |cx| {
                        if let Some(window) = cx.active_window() {
                            let _ = window.update(cx, |_, window, cx| bottom::close_tool(&session, Tool::Resources, window, cx));
                        }
                    });
                }
            }),
        ];
        let mut this = Self {
            session,
            key,
            contents,
            table: ResourceTable::default(),
            error: None,
            done: false,
            started: false,
            task: None,
            _subscriptions: subscriptions,
        };
        this.start(cx);
        this
    }

    /// Read the table, page by page, once the APK's members are known.
    fn start(&mut self, cx: &mut Context<Self>) {
        if self.started {
            return;
        }
        let Some(index) = self.contents.read(cx).layout().and_then(|layout| layout.resources.as_ref()).map(|member| member.index) else {
            return;
        };
        let Some(client) = self.session.read(cx).get(self.key).and_then(|binary| binary.client.clone()) else {
            return;
        };
        self.started = true;
        let member = self.contents.update(cx, |contents, cx| contents.member_id(index, cx));
        self.task = Some(cx.spawn(async move |this, cx| {
            let member = match member.await {
                Ok(member) => member,
                Err(message) => {
                    let _ = this.update(cx, |this, cx| {
                        this.error = Some(message.into());
                        cx.notify();
                    });
                    return;
                }
            };
            let mut offset = Some(0);
            let mut read = 0;
            while let Some(at) = offset.filter(|_| read < MAX_ROWS) {
                let reply = call(&client, "android_resources", apk::resources_arguments(&member.binary_id, at)).await;
                let next = this.update(cx, |this, cx| {
                    let next = match reply.and_then(|reply| this.table.add_page(&reply).map(|_| this.table.next_offset)) {
                        Ok(next) => next,
                        Err(message) => {
                            this.error = Some(message.into());
                            None
                        }
                    };
                    cx.notify();
                    next
                });
                offset = next.ok().flatten().filter(|next| *next > at);
                read += apk::RESOURCE_PAGE;
            }
            let _ = this.update(cx, |this, cx| {
                this.done = true;
                cx.notify();
            });
        }));
    }
}

fn row(ix: usize, resource: &Resource, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let mono = t.mono_font.clone();
    h_flex()
        .id(("binary-resource", ix))
        .h(px(22.))
        .gap(px(8.))
        .px(px(8.))
        .text_size(px(11.5))
        .child(div().w(px(84.)).flex_none().font_family(mono.clone()).text_color(t.blue).child(format!("0x{:08x}", resource.id)))
        .child(div().w(px(80.)).flex_none().text_color(t.text_muted).truncate().child(resource.type_name.clone()))
        .child(div().w(px(200.)).flex_none().text_color(t.text).truncate().child(resource.name.clone()))
        .child(div().w(px(90.)).flex_none().text_color(t.text_muted).truncate().child(if resource.config.is_empty() {
            "default".to_owned()
        } else {
            resource.config.clone()
        }))
        .child(div().flex_1().min_w_0().font_family(mono).text_color(t.text_secondary).truncate().child(resource.value.clone()))
        .into_any_element()
}

impl Render for ResourcesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if let Some(error) = &self.error.clone().filter(|_| self.table.resources.is_empty()) {
            return div().p(px(16.)).text_size(px(12.)).text_color(t.text_muted).child(error.clone()).into_any_element();
        }
        if self.table.resources.is_empty() {
            let words = if self.done { "The table has no entries." } else { "Reading the resource table…" };
            return div().p(px(16.)).text_size(px(12.)).text_color(t.text_muted).child(words).into_any_element();
        }
        let count = self.table.resources.len();
        div()
            .size_full()
            .py(px(6.))
            .px(px(8.))
            .child(
                uniform_list(
                    "binary-resources",
                    count,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|ix| row(ix, &this.table.resources[ix], cx)).collect::<Vec<_>>()
                    }),
                )
                .size_full(),
            )
            .into_any_element()
    }
}
