//! A method document (frame D1): one DEX method of an Android app as
//! pseudocode (the C view, offsets in the address column) or as its Dalvik
//! bytecode. The chrome over it: "classes.dex › package › Class.method"
//! with "Ask about this method", and the header: the method's name, how
//! complete its pseudocode is, "Dalvik · 20 code units · 4 registers" and
//! the Pseudocode · Bytecode switch. A call to a native method gets the
//! card that links it to its library export ([`super::jni`]).

use std::{collections::HashSet, rc::Rc};

use dove_binary::wire::{
    apk::{self, JniBinding},
    dex::{self, CodeItem, InstructionPage, MethodPage},
    managed,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Kind, PageKey, contents::call, jni::JniCard, parts};
use crate::{
    binary::session::{BinaryKey, BinarySession, Page, Shown, Stop},
    pages::binary::{
        CodeView,
        bottom::Tool,
        code::{CodeEvent, CodeState, Decoration, Source},
        document::{Crumb, Document, DocumentId, DocumentView, Kind as DocumentKind},
    },
    theme::{Tokens, tokens},
};

pub const KIND: DocumentKind = DocumentKind { name: Kind::Method.name(), open };

fn open(id: &DocumentId, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let key = PageKey::decode(&id.key)?;
    let PageKey::Dex { .. } = key else {
        return None;
    };
    // An app's method brings its Manifest and Resources tabs (frame D1),
    // once the workspace that opens this document is done updating.
    let (tabs_session, binary) = (session.clone(), id.binary);
    window.defer(cx, move |window, cx| {
        super::manifest::show(&tabs_session, binary, false, window, cx);
        super::resources::show(&tabs_session, binary, false, window, cx);
    });
    let doc = cx.new(|cx| MethodDocument::new(session.clone(), id.binary, key, cx));
    Some(Rc::new(doc))
}

/// What the document shows of the method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Pseudocode,
    Bytecode,
}

pub struct MethodDocument {
    session: Entity<BinarySession>,
    /// The APK.
    key: BinaryKey,
    page: PageKey,
    member: usize,
    dex: String,
    class: usize,
    method_index: u32,
    method: Option<dex::Method>,
    code_item: Option<CodeItem>,
    instructions: Option<Result<Vec<dex::Instruction>, SharedString>>,
    mode: Mode,
    code: Entity<CodeView>,
    /// Calls already looked at for a native target.
    probed: HashSet<(String, String)>,
    cards: Vec<(usize, Entity<JniCard>)>,
    focus_handle: FocusHandle,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl MethodDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, page: PageKey, cx: &mut Context<Self>) -> Self {
        let PageKey::Dex { member, ref dex, class, method } = page else {
            unreachable!("a method document is opened for a DEX method");
        };
        let dex = dex.clone();
        let selector = managed::MethodSelector::Dex { class_index: class, method_index: method };
        let managed = managed::Method { binary_id: dex.clone(), selector, name: String::new() };
        let code = cx.new(|cx| CodeView::for_method(session.clone(), key, managed, cx));
        let subscriptions = vec![
            cx.observe(&code, |_, _, cx| cx.notify()),
            cx.subscribe(&code, |this, _, event: &CodeEvent, cx| {
                if matches!(event, CodeEvent::Loaded) {
                    this.find_native_calls(cx);
                }
            }),
        ];
        let mut this = Self {
            session,
            key,
            page,
            member,
            dex,
            class,
            method_index: method,
            method: None,
            code_item: None,
            instructions: None,
            mode: Mode::Pseudocode,
            code,
            probed: HashSet::new(),
            cards: Vec::new(),
            focus_handle: cx.focus_handle(),
            tasks: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.fetch(cx);
        this
    }

    fn client(&self, cx: &App) -> Option<dove_binary::Client> {
        self.session.read(cx).get(self.key)?.client.clone()
    }

    /// The method's name and signature, and its code item.
    fn fetch(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client(cx) else {
            return;
        };
        let (dex, class, index) = (self.dex.clone(), self.class, self.method_index);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let mut found = None;
            let mut offset = Some(0);
            while let Some(at) = offset {
                let Ok(page) = call(&client, "read_dex_class_methods", dex::methods_arguments(&dex, class, at))
                    .await
                    .and_then(|reply| MethodPage::parse(&reply))
                else {
                    break;
                };
                found = page.methods.into_iter().find(|method| method.method_index == index);
                offset = page.next.filter(|next| found.is_none() && *next > at);
            }
            // Every page of the bytecode: a page ends at a code unit.
            let code = async {
                let mut first = InstructionPage::parse(
                    &call(&client, "read_dex_method_instructions", dex::instructions_arguments(&dex, class, index, 0)).await?,
                )?;
                let mut next = first.next;
                while let Some(unit) = next {
                    let page = InstructionPage::parse(
                        &call(&client, "read_dex_method_instructions", dex::instructions_arguments(&dex, class, index, unit)).await?,
                    )?;
                    next = page.next.filter(|after| *after > unit && !page.instructions.is_empty());
                    first.instructions.extend(page.instructions);
                }
                Ok::<_, String>(first)
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.method = found;
                if let Ok(page) = &code {
                    this.code_item = page.code;
                }
                this.instructions = Some(code.map(|page| page.instructions).map_err(SharedString::from));
                cx.notify();
            });
        }));
    }

    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
        }
    }

    fn title(&self) -> SharedString {
        self.method.as_ref().map_or_else(|| SharedString::from(format!("method {}", self.method_index)), |method| method.title().into())
    }

    fn name(&self) -> SharedString {
        self.method
            .as_ref()
            .map_or_else(|| SharedString::from(format!("method {}", self.method_index)), |method| method.name.clone().into())
    }

    /// Calls in the pseudocode to methods of this app: the native ones get
    /// their binding card under the call.
    fn find_native_calls(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client(cx) else {
            return;
        };
        let Some(contents) = super::contents(&self.session, self.key, cx) else {
            return;
        };
        let Some(apk_id) = self.session.read(cx).get(self.key).and_then(|binary| binary.binary_id.clone()) else {
            return;
        };
        let layout = contents.read(cx).layout().cloned();
        let Some(layout) = layout else {
            return;
        };
        let lines: Vec<(usize, String)> =
            self.code.read(cx).lines().iter().enumerate().map(|(ix, line)| (ix + 1, line.text.clone())).collect();
        for (line, text) in lines {
            let Some((owner, name)) = invoked(&text) else {
                continue;
            };
            // Framework calls are not this app's native code.
            if owner.starts_with("Landroid/")
                || owner.starts_with("Ljava/")
                || owner.starts_with("Ljavax/")
                || owner.starts_with("Lkotlin/")
                || !self.probed.insert((owner.clone(), name.clone()))
            {
                continue;
            }
            let (client, dex, member, apk_id) = (client.clone(), self.dex.clone(), self.member, apk_id.clone());
            let libraries: Vec<usize> = layout
                .primary_abi()
                .map(|abi| layout.libraries.iter().filter(|library| library.abi == abi).map(|library| library.member.index).collect())
                .unwrap_or_default();
            self.tasks.push(cx.spawn(async move |this, cx| {
                let Some((method, binding)) = native_binding(&client, &apk_id, &dex, member, &libraries, &owner, &name).await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let card = cx.new(|_| JniCard::new(this.session.clone(), this.key, method, binding));
                    this.cards.push((line, card));
                    this.decorate(cx);
                });
            }));
        }
    }

    fn decorate(&mut self, cx: &mut Context<Self>) {
        let decorations = self.cards.iter().map(|(line, card)| Decoration::line(*line).below(card.clone().into())).collect();
        self.code.update(cx, |code, cx| code.set_decorations(Source::Packages, decorations, cx));
    }

    fn render_header(&self, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let state = self.code.read(cx).summary().map_or(CodeState::Decompiling, |summary| summary.state);
        let (label, color) = match state {
            CodeState::Complete => ("Complete", t.green),
            CodeState::Partial => ("Partial", t.yellow),
            CodeState::Decompiling => ("Decompiling", t.text_muted),
            CodeState::Failed => ("Failed", t.red),
        };
        let facts = match &self.code_item {
            Some(code) => format!("Dalvik · {}", code.label()),
            None => "Dalvik".to_owned(),
        };
        let switch = [(Mode::Pseudocode, IconName::Braces, 8.5, "Pseudocode"), (Mode::Bytecode, IconName::Cpu, 11., "Bytecode")]
            .into_iter()
            .map(|(mode, icon, size, label)| {
                parts::segment(("binary-method-mode", mode as usize), icon, size, label, self.mode == mode, t)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
            });
        parts::header("binary-method-header", t)
            .child(parts::title(self.name(), t))
            .child(parts::chip(label, color))
            .child(parts::facts(facts, t))
            .child(div().flex_1())
            .child(parts::switch(t).children(switch))
    }

    fn render_bytecode(&self, t: &Tokens) -> AnyElement {
        let rows = match &self.instructions {
            None => return parts::message("binary-bytecode", "Reading the bytecode…", t).into_any_element(),
            Some(Err(message)) => return parts::message("binary-bytecode", message.clone(), t).into_any_element(),
            Some(Ok(rows)) => rows.clone(),
        };
        let mono = t.mono_font.clone();
        div()
            .id("binary-bytecode")
            .size_full()
            .overflow_y_scroll()
            .pt(px(4.))
            .children(rows.into_iter().enumerate().map(|(ix, row)| {
                h_flex()
                    .id(("binary-bytecode-row", ix))
                    .h(px(20.))
                    .font_family(mono.clone())
                    .child(div().w(px(70.)).pl(px(20.)).text_size(px(11.)).text_color(t.syntax.address).child(dex::unit_label(row.unit)))
                    .child(
                        div()
                            .w(px(34.))
                            .text_right()
                            .pr(px(10.))
                            .text_size(px(11.5))
                            .text_color(t.text_faint)
                            .child(format!("{:02}", ix + 1)),
                    )
                    .child(div().w(px(13.)))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .text_size(px(12.5))
                            .child(div().text_color(t.syntax.keyword).child(row.mnemonic))
                            .when_some(row.operand, |line, operand| line.child(div().text_color(t.code_text).child(operand))),
                    )
            }))
            .into_any_element()
    }
}

/// The class and name a pseudocode line's call names: `owner="L…;" name="…"`.
fn invoked(text: &str) -> Option<(String, String)> {
    let owner = text.split("owner=\"").nth(1)?.split('"').next()?;
    let name = text.split(" name=\"").nth(1)?.split('"').next()?;
    (owner.starts_with('L') && owner.ends_with(';')).then(|| (owner.to_owned(), name.to_owned()))
}

/// The binding of `owner.name` when it is a native method of this DEX: the
/// first library of the primary ABI whose export the engine links.
async fn native_binding(
    client: &dove_binary::Client,
    apk: &str,
    dex: &str,
    member: usize,
    libraries: &[usize],
    owner: &str,
    name: &str,
) -> Option<(dex::Method, JniBinding)> {
    let reply = call(client, "find_dex_methods", dex::find_arguments(dex, name, Some(owner))).await.ok()?;
    let method = dex::parse_found(&reply).ok()?.into_iter().map(|found| found.method).find(|method| method.is_native())?;
    let mut best = None;
    for library in libraries {
        let Ok(reply) =
            call(client, "android_jni_binding", apk::jni_arguments(apk, member, *library, method.class_index, method.method_index)).await
        else {
            continue;
        };
        let Ok(binding) = JniBinding::parse(&reply) else {
            continue;
        };
        let complete = binding.state == apk::BindingState::Complete;
        best = Some(binding);
        if complete {
            break;
        }
    }
    Some((method, best?))
}

impl Focusable for MethodDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for MethodDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId { binary: self.key, kind: KIND.name, key: self.page.encode().into() }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::SquareFunction
    }

    fn title(&self, _: &App) -> SharedString {
        self.title()
    }

    fn crumbs(&self, cx: &App) -> Vec<Crumb> {
        let mut crumbs = Vec::new();
        if let Some(contents) = super::contents_if_open(&self.session, self.key, cx) {
            crumbs.extend(contents.read(cx).dex_name(self.member).map(Crumb::text));
        }
        if let Some(method) = &self.method {
            let (package, _) = dex::split_class(&method.class);
            if !package.is_empty() {
                crumbs.push(Crumb::text(package.to_owned()));
            }
        }
        crumbs.push(Crumb::text(self.title()));
        crumbs
    }

    fn ask(&self, _: &App) -> Option<SharedString> {
        Some("Ask about this method".into())
    }

    fn ask_pressed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(Box::new(crate::binary::AskAboutFunction), cx);
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(Page { kind: KIND.name, key: self.page.encode().into() })
    }

    fn shown(&self, cx: &App) -> Shown {
        let dex = super::contents_if_open(&self.session, self.key, cx)
            .and_then(|contents| contents.read(cx).dex_name(self.member))
            .unwrap_or_else(|| "classes.dex".to_owned());
        let mode = match self.mode {
            Mode::Pseudocode => "Pseudocode",
            Mode::Bytecode => "Bytecode",
        };
        Shown {
            binary: Some(self.key),
            kind: KIND.name,
            title: self.title(),
            mode: Some(mode),
            line: self.code.read(cx).selected_line(),
            status: vec![format!("{dex} · {}", self.name()).into(), "APK · DEX".into(), "Dalvik".into(), mode.into()],
            whole: true,
            ..Shown::default()
        }
    }

    fn header(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        Some(self.render_header(&t, cx).into_any_element())
    }

    fn hides_tools(&self, _: &App) -> &'static [Tool] {
        &[Tool::CallTree, Tool::Bytes]
    }
}

impl Render for MethodDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = match self.mode {
            Mode::Pseudocode => self.code.clone().into_any_element(),
            Mode::Bytecode => self.render_bytecode(&t),
        };
        div().id("binary-method").track_focus(&self.focus_handle).size_full().child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_calls_target_reads_from_the_engines_pseudocode() {
        let line = r#"result_L2 = invoke-virtual method@47 owner="Landroid/content/Intent;" name="getAction" (receiver=ref(v2));"#;
        assert_eq!(invoked(line), Some(("Landroid/content/Intent;".to_owned(), "getAction".to_owned())));
        let line = r#"result_L9 = invoke-static method@7 owner="Lcom/example/notes/sync/NativeBridge;" name="decrypt" (ref(v1), ref(v3));"#;
        assert_eq!(invoked(line), Some(("Lcom/example/notes/sync/NativeBridge;".to_owned(), "decrypt".to_owned())));
        assert_eq!(invoked("v1 = 3;"), None);
    }
}
