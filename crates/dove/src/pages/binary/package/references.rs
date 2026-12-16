//! The References tab of an Android method (frame D1): who sends the
//! broadcast the method's receiver handles ("Who sends
//! com.example.notes.SYNC": every line of the app's pseudocode naming that
//! action), and how the manifest declares the receiver ("Declared in the
//! manifest", with the warning when any app may send it).
//!
//! The engine has no references for DEX code, so the senders come from the
//! DEX's sweep: every method decompiled, its lines searched for the action.

use std::collections::HashMap;

use dove_binary::wire::{
    apk::{ComponentKind, Manifest},
    dex::{self, MethodPage, SweepProgress},
    excerpt,
    managed::{ManagedPage, Runtime},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use super::{PageKey, contents::call};
use crate::{
    binary::session::{BinaryKey, BinarySession},
    pages::binary::{
        document::DocumentId,
        references::{
            code::ExcerptState,
            rows::{self, Pencil},
        },
    },
    theme::tokens,
};

/// The most methods searched for senders.
const MAX_METHODS: usize = 5000;

#[derive(Default)]
struct Views(Vec<(DocumentId, WeakEntity<AppReferences>)>);

impl Global for Views {}

/// The References view of method document `id`: one per document,
/// cached, so it can be asked for every frame.
pub fn view(session: &Entity<BinarySession>, id: &DocumentId, cx: &mut App) -> AnyView {
    if let Some(view) = cx.default_global::<Views>().0.iter().find(|(known, _)| known == id).and_then(|(_, view)| view.upgrade()) {
        return view.into();
    }
    let view = cx.new(|cx| AppReferences::new(session.clone(), id.binary, PageKey::decode(&id.key), cx));
    let views = cx.default_global::<Views>();
    views.0.retain(|(_, view)| view.upgrade().is_some());
    views.0.push((id.clone(), view.downgrade()));
    view.into()
}

/// A line naming the action.
#[derive(Clone, Debug)]
struct Sender {
    /// Byte offset in the method.
    offset: u64,
    method: String,
    line: String,
}

enum Senders {
    Searching { done: usize, of: usize },
    Found { senders: Vec<Sender>, searched: usize, of: usize },
    Failed(SharedString),
}

pub struct AppReferences {
    session: Entity<BinarySession>,
    key: BinaryKey,
    page: Option<PageKey>,
    class: Option<String>,
    manifest: Option<Result<std::rc::Rc<Manifest>, SharedString>>,
    action: Option<String>,
    senders: Option<Senders>,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl AppReferences {
    fn new(session: Entity<BinarySession>, key: BinaryKey, page: Option<PageKey>, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(contents) = super::contents(&session, key, cx) {
            subscriptions.push(cx.observe(&contents, |this, _, cx| this.refresh(cx)));
        }
        let mut this = Self {
            session,
            key,
            page,
            class: None,
            manifest: None,
            action: None,
            senders: None,
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.read_class(cx);
        this.refresh(cx);
        this
    }

    fn client(&self, cx: &App) -> Option<dove_binary::Client> {
        self.session.read(cx).get(self.key)?.client.clone()
    }

    /// The method's class, by its name in the DEX.
    fn read_class(&mut self, cx: &mut Context<Self>) {
        let (Some(PageKey::Dex { dex, class, method, .. }), Some(client)) = (self.page.clone(), self.client(cx)) else {
            return;
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let mut offset = Some(0);
            let mut found = None;
            while let Some(at) = offset {
                let Ok(page) = call(&client, "read_dex_class_methods", dex::methods_arguments(&dex, class, at))
                    .await
                    .and_then(|reply| MethodPage::parse(&reply))
                else {
                    break;
                };
                found = page.methods.iter().find(|m| m.method_index == method).map(|m| m.class.clone()).or(found);
                offset = page.next.filter(|next| found.is_none() && *next > at);
            }
            let _ = this.update(cx, |this, cx| {
                this.class = found;
                this.refresh(cx);
            });
        }));
    }

    /// Read the manifest; once the class is known, start the search for
    /// its action's senders.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(contents) = super::contents(&self.session, self.key, cx) {
            self.manifest = contents.update(cx, |contents, cx| contents.manifest(cx));
        }
        let action = match (&self.manifest, &self.class) {
            (Some(Ok(manifest)), Some(class)) => {
                manifest.component(class).filter(|c| c.kind == ComponentKind::Receiver).and_then(|c| c.actions.first().cloned())
            }
            _ => None,
        };
        if action.is_some() && self.action.is_none() {
            self.action = action;
            self.search(cx);
        }
        cx.notify();
    }

    /// Every method of the DEX decompiled (its sweep), its lines searched
    /// for the action's literal.
    fn search(&mut self, cx: &mut Context<Self>) {
        let (Some(PageKey::Dex { dex, .. }), Some(client), Some(action)) = (self.page.clone(), self.client(cx), self.action.clone()) else {
            return;
        };
        self.senders = Some(Senders::Searching { done: 0, of: 0 });
        let needle = format!("\"{action}\"");
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = async {
                let mut progress = SweepProgress::parse(&call(&client, "prepare_dex_sweep", json!({"binary_id": dex})).await?)?;
                let sweep = progress.sweep_id.clone();
                while !progress.finished() {
                    progress = SweepProgress::parse(&call(&client, "run_dex_sweep_slice", dex::sweep_arguments(&dex, &sweep)).await?)?;
                    let (done, of) = (progress.methods - progress.pending, progress.methods);
                    let _ = this.update(cx, |this, cx| {
                        this.senders = Some(Senders::Searching { done, of });
                        cx.notify();
                    });
                }
                let mut rows = Vec::new();
                let mut offset = Some(0);
                while let Some(at) = offset {
                    let (page, next) = dex::parse_sweep_page(&call(&client, "read_dex_sweep", dex::sweep_page_arguments(&dex, &sweep, at)).await?)?;
                    offset = next.filter(|next| *next > at && !page.is_empty());
                    rows.extend(page);
                }
                let of = rows.len();
                let mut names: HashMap<usize, Vec<dex::Method>> = HashMap::new();
                let mut senders = Vec::new();
                for row in rows.iter().take(MAX_METHODS) {
                    let Some(artifact) = &row.artifact_id else {
                        continue;
                    };
                    let arguments = json!({"binary_id": dex, "class_index": row.class_index, "method_index": row.method_index, "artifact_id": artifact, "limit": 512, "max_reply_bytes": 262_144});
                    let Ok(reply) = call(&client, "read_dex_decompilation", arguments).await else {
                        continue;
                    };
                    let page = ManagedPage::parse(Runtime::Dex, &reply);
                    for line in page.lines.iter().filter(|line| line.text.contains(&needle)) {
                        if let std::collections::hash_map::Entry::Vacant(slot) = names.entry(row.class_index) {
                            let methods = call(&client, "read_dex_class_methods", dex::methods_arguments(&dex, row.class_index, 0)).await.and_then(|reply| MethodPage::parse(&reply)).map(|page| page.methods).unwrap_or_default();
                            slot.insert(methods);
                        }
                        let method = names[&row.class_index].iter().find(|m| m.method_index == row.method_index).map(|m| m.title()).unwrap_or_else(|| format!("method {}", row.method_index));
                        senders.push(Sender { offset: line.source.as_ref().map_or(0, |source| source.address), method, line: line.text.trim().to_owned() });
                    }
                }
                Ok::<_, String>(Senders::Found { senders, searched: of.min(MAX_METHODS), of })
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.senders = Some(result.unwrap_or_else(|message| Senders::Failed(message.into())));
                cx.notify();
            });
        }));
    }
}

impl Render for AppReferences {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let mut body = v_flex().id("binary-app-references").size_full().overflow_y_scroll().py(px(6.)).px(px(16.));
        let component = match (&self.manifest, &self.class) {
            (Some(Ok(manifest)), Some(class)) => {
                manifest.component(class).map(|component| (manifest.declaration(component), component.exposure()))
            }
            _ => None,
        };
        if let Some(action) = &self.action {
            let count = match &self.senders {
                Some(Senders::Found { senders, .. }) => Some(senders.len().to_string()),
                _ => None,
            };
            body = body.child(rows::head(format!("Who sends {action}"), count, &t));
            match &self.senders {
                None | Some(Senders::Searching { .. }) => {
                    let words = match &self.senders {
                        Some(Senders::Searching { done, of }) if *of > 0 => format!("Reading the app's methods… {done} of {of}"),
                        _ => "Reading the app's methods…".to_owned(),
                    };
                    body = body.child(rows::quiet(words, &t));
                }
                Some(Senders::Failed(message)) => body = body.child(rows::quiet(message.clone(), &t)),
                Some(Senders::Found { senders, searched, of }) => {
                    if senders.is_empty() {
                        body = body.child(rows::quiet("No method of this app names it; other apps may still send it.", &t));
                    }
                    for (ix, sender) in senders.iter().enumerate() {
                        body = body.child(
                            rows::row(("binary-app-sender", ix), false, &t)
                                .child(rows::site_cell(sender.offset, &t).w(px(64.)))
                                .child(rows::function_cell(sender.method.clone().into(), true, Pencil::None, 200., &t))
                                .child(rows::excerpt_cell(&ExcerptState::Ready(excerpt::plain(&sender.line)), |_, _| false, &t)),
                        );
                    }
                    if searched < of {
                        body = body.child(rows::hint("binary-app-senders-hint", format!("Searched {searched} of {of} methods."), None, &t));
                    }
                }
            }
            body = body.child(div().h(px(8.)));
        }
        match (component, &self.manifest) {
            (Some((declaration, exposure)), _) => {
                body = body
                    .child(rows::head("Declared in the manifest", None, &t))
                    .child(
                        div()
                            .px(px(8.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(declaration),
                    )
                    .when_some(exposure, |body, warning| {
                        body.child(
                            h_flex()
                                .gap(px(6.))
                                .px(px(8.))
                                .pt(px(4.))
                                .child(Icon::new(IconName::TriangleAlert).size(px(10.)).text_color(t.yellow))
                                .child(div().text_size(px(11.5)).text_color(t.yellow).child(warning)),
                        )
                    });
            }
            (None, Some(Err(message))) => body = body.child(rows::quiet(message.clone(), &t)),
            (None, _) if self.action.is_none() => {
                body = body.child(rows::quiet(
                    "The engine has no references for app code; a method the manifest declares shows its declaration here.",
                    &t,
                ));
            }
            _ => {}
        }
        body
    }
}
