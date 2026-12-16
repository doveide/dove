//! Managed code (states 16, 17): a .NET assembly's, a Java class's or
//! archive's, or a WebAssembly module's methods, listed by the engine's
//! sweep with each one's own status ([`MethodsDocument`]), and one method
//! as pseudocode with offsets in place of addresses ([`ManagedDocument`],
//! the C view's body).

use std::rc::Rc;

use dove_binary::wire::{
    Status,
    managed::{self, MethodSelector, Runtime},
    sweeps::{self, Progress, Row},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::{Kind, contents::call, parts};
use crate::{
    binary::session::{BinaryKey, BinarySession, Page, Shown, Stop},
    pages::binary::{
        CodeView,
        bottom::Tool,
        code::CodeState,
        document::{Crumb, Document, DocumentId, DocumentView, Kind as DocumentKind},
    },
    theme::{Tokens, tokens},
};

pub const LIST: DocumentKind = DocumentKind { name: Kind::Methods.name(), open: open_list };
pub const METHOD: DocumentKind = DocumentKind { name: Kind::Managed.name(), open: open_method };

/// `cil`, `jvm`, `wasm`: a methods page's key.
fn runtime(key: &str) -> Option<Runtime> {
    Some(match key {
        "cil" => Runtime::Cil,
        "jvm" => Runtime::Jvm,
        "wasm" => Runtime::Wasm,
        _ => return None,
    })
}

/// `.NET · CIL`, `Java`, `WebAssembly`: what runs the code.
fn runtime_label(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::Cil => ".NET · CIL",
        Runtime::Jvm => "Java",
        Runtime::Wasm => "WebAssembly",
        Runtime::Dex => "Dalvik",
    }
}

/// A method page's key: `<runtime>:<binary id>:<selector>`.
pub fn method_key(binary_id: &str, selector: MethodSelector) -> String {
    match selector {
        MethodSelector::Cil { token } => format!("cil:{binary_id}:{token}"),
        MethodSelector::Jvm { method_index } => format!("jvm:{binary_id}:{method_index}"),
        MethodSelector::Wasm { index } => format!("wasm:{binary_id}:{index}"),
        MethodSelector::Dex { class_index, method_index } => format!("dex:{binary_id}:{class_index}.{method_index}"),
    }
}

pub fn parse_method_key(key: &str) -> Option<(String, MethodSelector)> {
    let mut parts = key.splitn(3, ':');
    let (kind, binary, rest) = (parts.next()?, parts.next()?, parts.next()?);
    let selector = match kind {
        "cil" => MethodSelector::Cil { token: rest.parse().ok()? },
        "jvm" => MethodSelector::Jvm { method_index: rest.parse().ok()? },
        "wasm" => MethodSelector::Wasm { index: rest.parse().ok()? },
        _ => return None,
    };
    Some((binary.to_owned(), selector))
}

fn open_list(id: &DocumentId, session: &Entity<BinarySession>, _: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let runtime = runtime(&id.key)?;
    let doc = cx.new(|cx| MethodsDocument::new(session.clone(), id.binary, runtime, cx));
    Some(Rc::new(doc))
}

fn open_method(id: &DocumentId, session: &Entity<BinarySession>, _: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let (binary_id, selector) = parse_method_key(&id.key)?;
    let doc = cx.new(|cx| ManagedDocument::new(session.clone(), id.binary, binary_id, selector, cx));
    Some(Rc::new(doc))
}

/// How a row's status reads and its colour.
fn status_chip(status: &Status, t: &Tokens) -> (&'static str, Hsla) {
    match status {
        Status::Complete => ("complete", t.green),
        Status::Partial => ("partial", t.yellow),
        Status::Unsupported => ("unsupported", t.text_muted),
        Status::Failed => ("failed", t.red),
        _ => ("waiting", t.text_muted),
    }
}

// ---- the list ----------------------------------------------------------------

pub struct MethodsDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    runtime: Runtime,
    progress: Option<Progress>,
    rows: Vec<Row>,
    error: Option<SharedString>,
    focus_handle: FocusHandle,
    task: Option<Task<()>>,
}

impl MethodsDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, runtime: Runtime, cx: &mut Context<Self>) -> Self {
        let mut this =
            Self { session, key, runtime, progress: None, rows: Vec::new(), error: None, focus_handle: cx.focus_handle(), task: None };
        this.load(cx);
        this
    }

    /// Prepare the sweep, list its rows, then decompile slice by slice,
    /// listing again as statuses land.
    fn load(&mut self, cx: &mut Context<Self>) {
        let Some((client, id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let Some((prepare, run, read)) = sweeps::tools(self.runtime) else {
            return;
        };
        let runtime = self.runtime;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let mut progress = Progress::parse(&call(&client, prepare, sweeps::prepare_arguments(&id)).await?)?;
                loop {
                    let mut rows = Vec::new();
                    let mut offset = Some(0);
                    while let Some(at) = offset {
                        let (page, next) = sweeps::parse_page(
                            runtime,
                            &id,
                            &call(&client, read, sweeps::page_arguments(&id, &progress.sweep_id, at)).await?,
                        )?;
                        offset = next.filter(|next| *next > at);
                        rows.extend(page);
                    }
                    let shown = progress.clone();
                    let _ = this.update(cx, |this, cx| {
                        this.rows = rows;
                        this.progress = Some(shown);
                        cx.notify();
                    });
                    if progress.finished() {
                        return Ok::<_, String>(());
                    }
                    progress = Progress::parse(&call(&client, run, sweeps::run_arguments(runtime, &id, &progress.sweep_id)).await?)?;
                }
            }
            .await;
            if let Err(message) = result {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(message.into());
                    cx.notify();
                });
            }
        }));
    }

    fn name(&self, cx: &App) -> SharedString {
        self.session.read(cx).get(self.key).map(|binary| binary.name.clone()).unwrap_or_default()
    }

    fn open_row(&mut self, row: &Row, cx: &mut Context<Self>) {
        let page = Page { kind: METHOD.name, key: method_key(&row.binary_id, row.selector).into() };
        let key = self.key;
        self.session.update(cx, |session, cx| session.navigate_page(key, page, cx));
    }
}

impl Focusable for MethodsDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for MethodsDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId { binary: self.key, kind: LIST.name, key: self.stop_key().into() }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::ListTree
    }

    fn title(&self, cx: &App) -> SharedString {
        self.name(cx)
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text("Methods")]
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(Page { kind: LIST.name, key: self.stop_key().into() })
    }

    fn shown(&self, cx: &App) -> Shown {
        Shown {
            binary: Some(self.key),
            kind: LIST.name,
            title: self.name(cx),
            status: vec![runtime_label(self.runtime).into()],
            ..Shown::default()
        }
    }

    fn header(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let facts = match &self.progress {
            Some(progress) if !progress.finished() => {
                format!("{} · {} methods · {} decompiled", runtime_label(self.runtime), progress.total, progress.total - progress.pending)
            }
            Some(progress) => format!("{} · {} methods", runtime_label(self.runtime), progress.total),
            None => runtime_label(self.runtime).to_owned(),
        };
        Some(
            parts::header("binary-methods-header", &t)
                .child(parts::title(self.name(cx), &t))
                .child(parts::facts(facts, &t))
                .into_any_element(),
        )
    }

    fn hides_tools(&self, _: &App) -> &'static [Tool] {
        &[Tool::CallTree, Tool::Bytes]
    }
}

impl MethodsDocument {
    fn stop_key(&self) -> &'static str {
        match self.runtime {
            Runtime::Cil => "cil",
            Runtime::Jvm => "jvm",
            _ => "wasm",
        }
    }
}

impl Render for MethodsDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if self.rows.is_empty() {
            let words = self.error.clone().unwrap_or_else(|| "Reading the methods…".into());
            return div()
                .id("binary-methods")
                .track_focus(&self.focus_handle)
                .size_full()
                .child(parts::message("binary-methods-wait", words, &t))
                .into_any_element();
        }
        let rows: Vec<AnyElement> = self
            .rows
            .clone()
            .into_iter()
            .enumerate()
            .map(|(ix, row)| {
                let (label, color) = status_chip(&row.status, &t);
                h_flex()
                    .id(("binary-methods-row", ix))
                    .flex_none()
                    .w_full()
                    .h(px(26.))
                    .gap(px(8.))
                    .px(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|row| row.bg(t.veil(0x0a)))
                    .child(
                        div().flex_1().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.syntax.function).child(row.label()),
                    )
                    .child(parts::chip(label, color))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_row(&row, cx)))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .id("binary-methods")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .py(px(12.))
            .px(px(20.))
            .gap(px(2.))
            .children(rows)
            .into_any_element()
    }
}

// ---- one method -----------------------------------------------------------------

pub struct ManagedDocument {
    key: BinaryKey,
    binary_id: String,
    selector: MethodSelector,
    code: Entity<CodeView>,
    /// A WebAssembly function's export name (its pseudocode names none).
    exported: Option<SharedString>,
    focus_handle: FocusHandle,
    _subscription: Subscription,
    _exports: Option<Task<()>>,
}

impl ManagedDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, binary_id: String, selector: MethodSelector, cx: &mut Context<Self>) -> Self {
        let method = managed::Method { binary_id: binary_id.clone(), selector, name: String::new() };
        let code = cx.new(|cx| CodeView::for_method(session.clone(), key, method, cx));
        let subscription = cx.observe(&code, |_, _, cx| cx.notify());
        let client = session.read(cx).get(key).and_then(|binary| binary.client.clone());
        let exports = match (selector, client) {
            (MethodSelector::Wasm { index }, Some(client)) => {
                let arguments = managed::exports_arguments(&binary_id);
                Some(cx.spawn(async move |this, cx| {
                    let Ok(reply) = call(&client, "inspect_artifact", arguments).await else {
                        return;
                    };
                    if let Some(name) = managed::export_name(&reply, index) {
                        let _ = this.update(cx, |this, cx| {
                            this.exported = Some(name.into());
                            cx.notify();
                        });
                    }
                }))
            }
            _ => None,
        };
        Self {
            key,
            binary_id,
            selector,
            code,
            exported: None,
            focus_handle: cx.focus_handle(),
            _subscription: subscription,
            _exports: exports,
        }
    }

    fn label(&self) -> String {
        Row { binary_id: self.binary_id.clone(), selector: self.selector, status: Status::Missing }.label()
    }

    fn title(&self, cx: &App) -> SharedString {
        self.code
            .read(cx)
            .summary()
            .and_then(|summary| summary.name)
            .or_else(|| self.exported.clone())
            .unwrap_or_else(|| self.label().into())
    }
}

impl Focusable for ManagedDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for ManagedDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId { binary: self.key, kind: METHOD.name, key: method_key(&self.binary_id, self.selector).into() }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::SquareFunction
    }

    fn title(&self, cx: &App) -> SharedString {
        self.title(cx)
    }

    fn crumbs(&self, cx: &App) -> Vec<Crumb> {
        vec![Crumb::text(self.title(cx))]
    }

    fn ask(&self, _: &App) -> Option<SharedString> {
        Some("Ask about this method".into())
    }

    fn ask_pressed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(Box::new(crate::binary::AskAboutFunction), cx);
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(Page { kind: METHOD.name, key: method_key(&self.binary_id, self.selector).into() })
    }

    fn shown(&self, cx: &App) -> Shown {
        let runtime = runtime_label(self.selector.runtime());
        Shown {
            binary: Some(self.key),
            kind: METHOD.name,
            title: self.title(cx),
            mode: Some("Pseudocode"),
            line: self.code.read(cx).selected_line(),
            status: vec![self.label().into(), runtime.into(), "Pseudocode".into()],
            whole: true,
            ..Shown::default()
        }
    }

    fn header(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let state = self.code.read(cx).summary().map_or(CodeState::Decompiling, |summary| summary.state);
        let (label, color) = match state {
            CodeState::Complete => ("complete", t.green),
            CodeState::Partial => ("partial", t.yellow),
            CodeState::Decompiling => ("decompiling", t.text_muted),
            CodeState::Failed => ("failed", t.red),
        };
        let facts = format!("{} · {}", runtime_label(self.selector.runtime()), self.label());
        Some(
            parts::header("binary-managed-header", &t)
                .child(parts::title(self.title(cx), &t))
                .child(parts::facts(facts, &t))
                .child(div().flex_1())
                .child(parts::chip(label, color))
                .into_any_element(),
        )
    }

    fn hides_tools(&self, _: &App) -> &'static [Tool] {
        &[Tool::CallTree, Tool::Bytes]
    }
}

impl Render for ManagedDocument {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().id("binary-managed").track_focus(&self.focus_handle).size_full().child(self.code.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn method_keys_round_trip() {
        for selector in
            [MethodSelector::Cil { token: 0x0600_0042 }, MethodSelector::Jvm { method_index: 3 }, MethodSelector::Wasm { index: 12 }]
        {
            assert_eq!(parse_method_key(&method_key("abc", selector)), Some(("abc".to_owned(), selector)));
        }
        assert_eq!(parse_method_key("dex:abc:1.2"), None, "DEX methods have their own document");
        assert_eq!(runtime("cil"), Some(Runtime::Cil));
        assert_eq!(runtime("x"), None);
    }
}
