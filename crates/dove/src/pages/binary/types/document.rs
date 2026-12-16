//! The Types document (frame B4): your C declarations in an editor, the
//! layout of the one the caret is in beside them, and the bar over both
//! ("Your types · C declarations · saved with the analysis", and whether
//! the C has errors).
//!
//! Every change is checked (`define_types` with `check`): mistakes show in
//! the text and the bar, and a clean text is saved with the analysis
//! (`define_types` replacing the stored definitions; a definition taken out
//! of the text is removed). "Apply to…" applies the type at the caret
//! (`apply_type`) and the Preview shows what it did to the function.

use std::collections::HashSet;
use std::time::Duration;

use dove_binary::{
    Client,
    wire::{
        apply_type::{Apply, ApplyReply, Undo},
        define_types::{self, DefineReply, Definition, Definitions, Layout, Outcome},
        types::{TypeKind, TypePage, TypeRow},
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::base::input::{Diagnostic, DiagnosticSeverity};
use gpui_kit::component::input::{
    Editor, EditorState, GutterGeometry, InputEvent, LineBackground, LineBackgroundCollection, Position, RopeExt as _, TabSize,
};
use gpui_kit::component::tooltip::{ManagedTooltipExt as _, Tooltip};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    KIND,
    apply::{ApplyEvent, ApplyForm, Start},
    model::{self, Block},
    page,
    preview::TypesPreview,
};
use crate::{
    binary::session::{BinaryKey, BinarySession, SessionEvent, Shown, Stop},
    pages::binary::{
        bottom::{self, Tool},
        document::{Crumb, Document, DocumentId},
    },
    theme::{Tokens, tokens, with_alpha},
};

/// How long typing pauses before the text is checked.
const CHECK_AFTER: Duration = Duration::from_millis(300);

/// The editor's gutter: the numbers right-aligned in a 40px column, the
/// code right after it (frame B4's `num` cells).
const GUTTER: GutterGeometry =
    GutterGeometry { min_column: px(37.), number_left: px(0.), number_right: px(9.), lane_left: px(0.), text_gap: px(3.) };

/// Where the text stands.
#[derive(Clone, Debug, Default, PartialEq)]
enum Check {
    /// Not checked yet.
    #[default]
    Unknown,
    Clean,
    /// Mistakes: (line, column, message), 1-based; line 0 is no place.
    Errors(Vec<(usize, usize, String)>),
    /// The engine could not be asked.
    Failed(SharedString),
}

/// The last type applied here, and how to take it back.
struct Applied {
    apply: Apply,
    undo: Undo,
}

pub struct TypesDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    focus_handle: FocusHandle,
    editor: Entity<EditorState>,
    /// The fill behind the declaration the caret is in.
    fill: LineBackgroundCollection,
    /// Stored definitions of yours, and the types applied.
    definitions: Vec<Definition>,
    applied: Vec<TypeRow>,
    /// The store's revision the lists were read at.
    revision: Option<u64>,
    /// The text as last read from or saved to the store; `None` until read.
    saved: Option<String>,
    /// The text the stored definitions gave when last read.
    generated: Option<String>,
    /// The next read follows a save of the text: it keeps the text as
    /// typed instead of the store's rendering of it.
    own_save: bool,
    load_error: Option<SharedString>,
    check: Check,
    /// Layouts from the last clean check, and the ABI they are for.
    layouts: Vec<Layout>,
    abi: Option<String>,
    blocks: Vec<Block>,
    /// The caret (0-based line and column), the declaration it is in, and
    /// the member of it on the caret's line.
    caret: (usize, usize),
    current: Option<String>,
    member: Option<usize>,
    /// A definition to put the caret on once the text is read.
    reveal: Option<String>,
    preview: Entity<TypesPreview>,
    /// The Preview tab was shown once (it isn't pushed forward again).
    preview_shown: bool,
    last_apply: Option<Applied>,
    form: Option<Entity<ApplyForm>>,
    /// Why an apply or undo failed.
    message: Option<SharedString>,
    _load: Option<Task<()>>,
    _check: Option<Task<()>>,
    _save: Option<Task<()>>,
    _apply: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl TypesDocument {
    pub fn new(session: Entity<BinarySession>, key: BinaryKey, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("c")
                .line_number(true)
                .line_number_text_size(px(11.5))
                .indent_guides(false)
                .searchable(false)
                .tab_size(TabSize { tab_size: 4, hard_tabs: false })
                .soft_wrap(false)
                .placeholder("struct conn { int fd; char name[16]; };")
        });
        let fill = editor.update(cx, |editor, cx| {
            editor.set_gutter_geometry(Some(GUTTER), cx);
            editor.set_padding_top(Some(px(8.)), cx);
            // Every number in the same faint ink (B4 lights none).
            editor.set_bright_line_numbers(Some(Vec::new()), cx);
            editor.create_line_backgrounds_collection(Vec::new(), cx)
        });
        let preview = cx.new(|_| TypesPreview::new(session.clone(), key));
        let learn = crate::binary::learn::Learn::of(&session, cx);
        let subscriptions = vec![
            cx.subscribe_in(&editor, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.edited(window, cx);
                }
            }),
            cx.observe_in(&editor, window, |this, _, window, cx| this.caret_moved(window, cx)),
            cx.subscribe_in(&session, window, move |this, _, event: &SessionEvent, window, cx| {
                if matches!(*event, SessionEvent::Ready(at) if at == key) {
                    this.load(window, cx);
                }
            }),
            // Agents store types too: Learn hears every change to the
            // binary's annotations.
            cx.observe_in(&learn, window, |this, _, window, cx| this.load(window, cx)),
        ];
        let mut this = Self {
            session,
            key,
            focus_handle: cx.focus_handle(),
            editor,
            fill,
            definitions: Vec::new(),
            applied: Vec::new(),
            revision: None,
            saved: None,
            generated: None,
            own_save: false,
            load_error: None,
            check: Check::Unknown,
            layouts: Vec::new(),
            abi: None,
            blocks: Vec::new(),
            caret: (0, 0),
            current: None,
            member: None,
            reveal: None,
            preview,
            preview_shown: false,
            last_apply: None,
            form: None,
            message: None,
            _load: None,
            _check: None,
            _save: None,
            _apply: None,
            _subscriptions: subscriptions,
        };
        this.load(window, cx);
        this
    }

    /// The connection and ID of the binary, once it is ready.
    fn binary(&self, cx: &App) -> Option<(Client, String)> {
        let binary = self.session.read(cx).get(self.key)?;
        Some((binary.client.clone()?, binary.binary_id.clone()?))
    }

    /// The types changed through this document: the views that read the
    /// binary's annotations (the sidebar's Types tab) read them again.
    fn wrote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let learn = crate::binary::learn::Learn::of(&self.session, cx);
        let key = self.key;
        learn.update(cx, |learn, cx| learn.refresh(key, cx));
        self.load(window, cx);
    }

    /// Put the caret on definition `name` (once the text is read).
    pub fn reveal(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal = name;
        self.apply_reveal(window, cx);
        let focus = self.editor.read(cx).focus_handle(cx);
        focus.focus(window, cx);
    }

    fn apply_reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saved.is_none() {
            return;
        }
        let Some(name) = self.reveal.take() else {
            return;
        };
        if let Some(block) = self.blocks.iter().find(|block| block.name == name) {
            let line = block.lines.start as u32;
            self.editor.update(cx, |editor, cx| editor.set_cursor_position(Position { line, character: 0 }, window, cx));
        }
    }

    /// Read the stored types: the definitions fill the editor unless you
    /// changed its text since it was last read or saved.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, id)) = self.binary(cx) else {
            return;
        };
        self._load = Some(cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            let mut definitions = Vec::new();
            let mut applied = Vec::new();
            let mut revision = None;
            let mut offset = 0;
            let result = loop {
                let reply = match super::ask(&client, "types", define_types::definitions_arguments(&id, offset), &executor).await {
                    Ok(reply) => reply,
                    Err(message) => break Err(message),
                };
                let page = match (Definitions::parse(&reply), TypePage::parse(&reply)) {
                    (Ok(page), Ok(rows)) => {
                        applied.extend(
                            rows.rows
                                .into_iter()
                                .filter(|row| matches!(row.kind, TypeKind::Signature | TypeKind::Variable | TypeKind::Global)),
                        );
                        page
                    }
                    (Err(message), _) | (_, Err(message)) => break Err(message.into()),
                };
                revision = page.revision.or(revision);
                definitions.extend(page.rows);
                match page.next_offset.filter(|next| *next > offset) {
                    Some(next) => offset = next,
                    None => break Ok(()),
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => this.loaded(definitions, applied, revision, window, cx),
                    Err(message) => this.load_error = Some(message),
                }
                cx.notify();
            });
        }));
    }

    fn loaded(
        &mut self,
        definitions: Vec<Definition>,
        applied: Vec<TypeRow>,
        revision: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = model::editor_text(&definitions);
        let current = self.editor.read(cx).value().to_string();
        // The store's text replaces the editor's the first time, and when
        // someone else changed the store while you hadn't touched the text;
        // never after your own save (it would move the caret as you type).
        let untouched = self.saved.as_deref().is_some_and(|saved| saved == current);
        let changed_elsewhere = untouched && !self.own_save && self.generated.as_deref() != Some(text.as_str());
        if self.saved.is_none() || changed_elsewhere {
            if current != text {
                self.editor.update(cx, |editor, cx| editor.set_value(text.clone(), window, cx));
            }
            self.saved = Some(text.clone());
        }
        self.own_save = false;
        self.generated = Some(text);
        self.definitions = definitions;
        self.applied = applied;
        self.revision = revision;
        self.load_error = None;
        self.blocks = model::blocks(&self.editor.read(cx).value());
        self.apply_reveal(window, cx);
        self.caret_moved(window, cx);
        self.schedule_check(Duration::ZERO, window, cx);
        self.refresh_preview(window, cx);
    }

    fn edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blocks = model::blocks(&self.editor.read(cx).value());
        self.caret_moved(window, cx);
        self.schedule_check(CHECK_AFTER, window, cx);
    }

    /// Check the text after `delay`; a clean text that differs from the
    /// stored one is saved.
    fn schedule_check(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, id)) = self.binary(cx) else {
            return;
        };
        self._check = Some(cx.spawn_in(window, async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(text) = this.update(cx, |this, cx| this.editor.read(cx).value().to_string()) else {
                return;
            };
            let executor = cx.background_executor().clone();
            let reply = if text.trim().is_empty() {
                Ok(None)
            } else {
                match super::ask(&client, "define_types", define_types::define_arguments(&id, &text, true), &executor).await {
                    Ok(reply) => DefineReply::parse(&reply).map(Some).map_err(SharedString::from),
                    Err(message) => Err(message),
                }
            };
            let _ = this.update_in(cx, |this, window, cx| this.checked(text, reply, window, cx));
        }));
    }

    fn checked(&mut self, text: String, reply: Result<Option<DefineReply>, SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).value() != text.as_str() {
            return;
        }
        match reply {
            Err(message) => self.check = Check::Failed(message),
            Ok(Some(reply)) if reply.outcome == Outcome::Rejected => self.check = Check::Errors(reply.problems()),
            Ok(reply) => {
                if let Some(reply) = reply {
                    self.abi = reply.abi.clone().or(self.abi.take());
                    self.layouts = reply.layouts;
                } else {
                    self.layouts.clear();
                }
                self.check = Check::Clean;
                if self.saved.as_deref().is_some_and(|saved| saved != text) {
                    self.save(text, window, cx);
                }
            }
        }
        self.show_problems(cx);
        cx.notify();
    }

    /// The mistakes, underlined in the text.
    fn show_problems(&mut self, cx: &mut Context<Self>) {
        let problems = match &self.check {
            Check::Errors(problems) => problems.clone(),
            _ => Vec::new(),
        };
        self.editor.update(cx, |editor, cx| {
            let lines: Vec<String> = problems
                .iter()
                .map(|(line, _, _)| if *line == 0 { String::new() } else { editor.text().slice_line(line - 1).to_string() })
                .collect();
            let Some(set) = editor.diagnostics_mut() else {
                return;
            };
            set.clear();
            for ((line, column, message), text) in problems.into_iter().zip(lines) {
                if line == 0 {
                    continue;
                }
                let start = column.saturating_sub(1).min(text.len());
                let word = text[start..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(text.len() - start).max(1);
                let (row, from, to) = ((line - 1) as u32, start as u32, (start + word) as u32);
                set.push(
                    Diagnostic::new(Position { line: row, character: from }..Position { line: row, character: to }, message)
                        .with_severity(DiagnosticSeverity::Error),
                );
            }
            cx.notify();
        });
    }

    /// Store `text` as your types; definitions no longer in it are removed
    /// (unless another one still uses them).
    fn save(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, id)) = self.binary(cx) else {
            return;
        };
        let before: Vec<(TypeKind, String)> = self.definitions.iter().map(|def| (def.layout.kind, def.layout.name.clone())).collect();
        self._save = Some(cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            let result = async {
                let mut kept: HashSet<String> = HashSet::new();
                if !text.trim().is_empty() {
                    let reply = super::ask(&client, "define_types", define_types::define_arguments(&id, &text, false), &executor).await?;
                    let reply = DefineReply::parse(&reply)?;
                    if reply.outcome == Outcome::Rejected {
                        return Err(SharedString::from(
                            reply.problems().into_iter().map(|(_, _, message)| message).collect::<Vec<_>>().join("\n"),
                        ));
                    }
                    for layout in &reply.layouts {
                        kept.insert(layout.name.clone());
                        for ty in layout.fields.iter().map(|field| field.ty.as_str()).chain(layout.target.as_deref()) {
                            kept.extend(model::identifiers(ty).map(str::to_owned));
                        }
                    }
                }
                for (kind, name) in before.iter().filter(|(_, name)| !kept.contains(name)) {
                    let reply =
                        super::ask(&client, "remove_types", define_types::remove_definition_arguments(&id, *kind, name), &executor).await?;
                    define_types::removed(&reply)?;
                }
                Ok::<_, SharedString>(())
            };
            let result = result.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        this.saved = Some(text);
                        this.own_save = true;
                        this.wrote(window, cx);
                    }
                    Err(message) => this.check = Check::Errors(vec![(0, 0, message.to_string())]),
                }
                cx.notify();
            });
        }));
    }

    /// The caret moved (or the text changed): which declaration and member
    /// it is in.
    fn caret_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let position = editor.cursor_position();
        let caret = (position.line as usize, position.character as usize);
        let current = model::block_at(&self.blocks, caret.0).map(|block| block.name.clone());
        let line = editor.text().slice_line(caret.0).to_string();
        let member = current.as_deref().and_then(|name| self.layout(name)).and_then(|layout| model::member_at(layout, &line));
        if caret == self.caret && current == self.current && member == self.member {
            return;
        }
        let moved_block = current != self.current;
        self.caret = caret;
        self.member = member;
        self.current = current;
        if moved_block {
            self.set_fill(cx);
            self.refresh_preview(window, cx);
        }
        cx.notify();
    }

    fn set_fill(&mut self, cx: &mut Context<Self>) {
        let t = tokens(cx);
        let block = self.current.as_deref().and_then(|name| self.blocks.iter().find(|block| block.name == name)).cloned();
        let fill = block
            .map(|block| {
                let text = self.editor.read(cx).text();
                let start = text.line_start_offset(block.lines.start);
                let end = text.line_end_offset(block.lines.end.saturating_sub(1).max(block.lines.start));
                vec![LineBackground::new(start..end.max(start + 1), with_alpha(t.blue, 0x0f))]
            })
            .unwrap_or_default();
        self.fill.set(fill, cx);
    }

    /// The layout of definition `name`: from the last clean check, else as
    /// stored.
    fn layout(&self, name: &str) -> Option<&Layout> {
        let checked = self.layouts.iter().filter(|layout| layout.name == name).max_by_key(|layout| layout.kind != TypeKind::Typedef);
        checked.or_else(|| {
            self.definitions
                .iter()
                .map(|def| &def.layout)
                .filter(|layout| layout.name == name)
                .max_by_key(|layout| layout.kind != TypeKind::Typedef)
        })
    }

    /// The Preview follows the last apply, else a function a type at the
    /// caret was applied to, else one any of your types was applied to.
    fn refresh_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names: HashSet<String> = self.definitions.iter().map(|def| def.layout.name.clone()).collect();
        let function = self
            .last_apply
            .as_ref()
            .and_then(|last| last.apply.function())
            .or_else(|| self.current.as_deref().and_then(|name| model::functions_using(&self.applied, name).first().copied()))
            .or_else(|| names.iter().find_map(|name| model::functions_using(&self.applied, name).first().copied()));
        let undo: Option<Box<dyn Fn(&mut Window, &mut App)>> =
            self.last_apply.as_ref().filter(|last| last.apply.function() == function).map(|_| {
                let this = cx.weak_entity();
                Box::new(move |window: &mut Window, cx: &mut App| {
                    let _ = this.update(cx, |this, cx| this.undo(window, cx));
                }) as Box<dyn Fn(&mut Window, &mut App)>
            });
        let revision = self.revision;
        self.preview.update(cx, |preview, cx| {
            preview.set_types(names, cx);
            preview.set_undo(undo, cx);
            preview.show(function, revision, cx);
        });
        if function.is_some() && !self.preview_shown {
            self.preview_shown = true;
            self.show_preview(window, cx);
        }
    }

    fn show_preview(&self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let view: AnyView = self.preview.clone().into();
        // Never inside the view's own update (the document may be opening).
        // The Preview's panel is 280 high (frame B4), the default 230.
        cx.defer_in(window, move |_, window, cx| {
            bottom::show_tool(&session, Tool::Preview, Some(view), window, cx);
            bottom::set_height(&session, px(280.), window, cx);
        });
    }

    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = self.current.as_deref().and_then(|name| self.layout(name)) else {
            return;
        };
        let ty = match layout.kind {
            TypeKind::Struct => format!("struct {}", layout.name),
            TypeKind::Union => format!("union {}", layout.name),
            TypeKind::Enum => format!("enum {}", layout.name),
            _ => layout.name.clone(),
        };
        let place = self.session.read(cx).get(self.key).and_then(|binary| binary.place.clone());
        let function = place.as_ref().and_then(|place| {
            let address = place.function?;
            Some((address, place.name.as_ref().map_or_else(|| format!("sub_{address:x}"), ToString::to_string)))
        });
        let first_argument = match self.abi.as_deref() {
            Some("win64") | None => "rcx",
            Some(abi) if abi.starts_with("sysv") => "rdi",
            Some(abi) if abi.starts_with("aapcs64") || abi.contains("arm64") => "x0",
            Some(_) => "rcx",
        };
        let start = Start { ty, function, address: place.and_then(|place| place.address), first_argument };
        let form = cx.new(|cx| ApplyForm::new(start, window, cx));
        self._subscriptions.push(cx.subscribe_in(&form, window, |this, _, event: &ApplyEvent, window, cx| match event {
            ApplyEvent::Cancel => {
                this.form = None;
                cx.notify();
            }
            ApplyEvent::Apply(apply) => this.apply(apply.clone(), window, cx),
        }));
        self.form = Some(form);
        self.message = None;
        cx.notify();
    }

    fn apply(&mut self, apply: Apply, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, id)) = self.binary(cx) else {
            return;
        };
        self._apply = Some(cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            let result = async {
                let before = super::ask(&client, "types", apply.before_arguments(&id), &executor).await?;
                let before = TypePage::parse(&before).map_err(SharedString::from)?;
                let key = apply.key();
                let undo = apply.undo(before.rows.iter().find(|row| row.key == key));
                let reply = super::ask(&client, "apply_type", apply.arguments(&id), &executor).await?;
                let reply = ApplyReply::parse(&reply).map_err(SharedString::from)?;
                Ok::<_, SharedString>((reply, undo))
            };
            let result = result.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let error = match result {
                    Ok((reply, undo)) if reply.stored() => {
                        this.last_apply = Some(Applied { apply, undo });
                        this.form = None;
                        // A partial apply is stored, but the C doesn't show all of it: say why.
                        this.message = reply
                            .message
                            .filter(|_| reply.outcome == dove_binary::wire::apply_type::Outcome::Partial)
                            .map(SharedString::from);
                        this.preview_shown = false;
                        this.wrote(window, cx);
                        None
                    }
                    Ok((reply, _)) => {
                        Some(reply.message.map_or_else(|| SharedString::from("The type was not applied."), SharedString::from))
                    }
                    Err(message) => Some(message),
                };
                if let Some(form) = &this.form {
                    form.update(cx, |form, cx| form.finish(error, cx));
                }
                cx.notify();
            });
        }));
    }

    /// Take the last apply back: what the entry held before is applied
    /// again, or the entry is removed.
    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, id)) = self.binary(cx) else {
            return;
        };
        let Some(last) = self.last_apply.take() else {
            return;
        };
        let (tool, arguments) = last.undo.call(&id);
        self._apply = Some(cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            let reply = super::ask(&client, tool, arguments, &executor).await;
            let failed = match reply {
                Ok(reply) if tool == "apply_type" => ApplyReply::parse(&reply).err().map(SharedString::from),
                Ok(reply) => define_types::removed(&reply).err().map(SharedString::from),
                Err(message) => Some(message),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                match failed {
                    Some(message) => {
                        this.message = Some(message);
                        this.last_apply = Some(last);
                    }
                    None => {
                        this.message = None;
                        this.wrote(window, cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Take the declaration at the caret out of the text; saving removes
    /// it from the store (the check refuses while another type uses it).
    fn remove_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block) = self.current.as_deref().and_then(|name| self.blocks.iter().find(|block| block.name == name)).cloned() else {
            return;
        };
        let text = self.editor.read(cx).value().to_string();
        let lines: Vec<&str> = text.lines().collect();
        let mut kept: Vec<&str> = lines[..block.lines.start.min(lines.len())].to_vec();
        let mut rest = &lines[block.lines.end.min(lines.len())..];
        // One blank line between declarations stays.
        while kept.last().is_some_and(|line| line.trim().is_empty()) && rest.first().is_some_and(|line| line.trim().is_empty()) {
            rest = &rest[1..];
        }
        if kept.is_empty() {
            while rest.first().is_some_and(|line| line.trim().is_empty()) {
                rest = &rest[1..];
            }
        }
        kept.extend(rest);
        let text = kept.join("\n").trim_end().to_owned();
        self.editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
        self.edited(window, cx);
    }

    fn render_bar(&self, t: &Tokens) -> Div {
        let (dot, label, tip): (Hsla, SharedString, Option<String>) = match &self.check {
            Check::Unknown => (t.text_faint, "Checking…".into(), None),
            Check::Clean => (t.green, "No errors".into(), None),
            Check::Errors(problems) => {
                let label = if problems.len() == 1 { "1 error".to_owned() } else { format!("{} errors", problems.len()) };
                let tip = problems
                    .iter()
                    .map(|(line, _, message)| if *line == 0 { message.clone() } else { format!("Line {line}: {message}") })
                    .collect::<Vec<_>>()
                    .join("\n");
                (t.red, label.into(), Some(tip))
            }
            Check::Failed(message) => (t.yellow, "Not checked".into(), Some(message.to_string())),
        };
        let chip = h_flex()
            .id("binary-types-check")
            .flex_none()
            .gap(px(5.))
            .pt(px(1.))
            .pb(px(1.))
            .pl(px(6.))
            .pr(px(7.))
            .rounded(px(8.))
            .bg(with_alpha(dot, 0x24))
            .child(div().flex_none().size(px(6.)).rounded_full().bg(dot))
            .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(dot).child(label))
            .when_some(tip, |chip, tip| chip.managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)));
        h_flex()
            .flex_none()
            .w_full()
            .h(px(40.))
            .gap(px(9.))
            .pl(px(16.))
            .pr(px(12.))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(div().flex_none().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Your types"))
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child("C declarations · saved with the analysis"))
            .child(div().flex_1())
            .child(chip)
    }

    fn render_layout(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let column = v_flex().flex_none().w(px(370.)).h_full().gap(px(6.)).p(px(14.)).border_l_1().border_color(t.veil(0x12));
        let architecture =
            self.session.read(cx).get(self.key).and_then(|binary| binary.facts.as_ref()).map(|facts| facts.architecture.to_string());
        let abi = self.abi.as_deref().map(define_types::abi_label);
        let Some(layout) = self.current.as_deref().and_then(|name| self.layout(name)) else {
            let words = match (&self.load_error, self.saved.is_some(), self.definitions.is_empty() && self.blocks.is_empty()) {
                (Some(error), _, _) => error.to_string(),
                (None, false, _) => "Reading your types…".to_owned(),
                (None, true, true) => "Write a struct, union, enum or typedef in C. Its layout shows here.".to_owned(),
                (None, true, false) => "Put the caret in a type to see its layout.".to_owned(),
            };
            return column
                .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Layout"))
                .child(div().text_size(px(11.5)).line_height(px(17.)).text_color(t.text_muted).child(words))
                .children(self.problems(t));
        };
        let mut facts = vec![layout.name.clone()];
        facts.extend(layout.size.map(model::bytes_label));
        facts.extend(architecture);
        let head = h_flex()
            .w_full()
            .gap(px(8.))
            .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Layout"))
            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(facts.join(" · ")));
        let caps = |text: &'static str| div().text_size(px(10.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint).child(text);
        let enumeration = layout.kind == TypeKind::Enum;
        let thead = h_flex()
            .w_full()
            .h(px(20.))
            .px(px(6.))
            .gap(px(8.))
            .child(div().flex_none().w(px(50.)).child(caps(if enumeration { "VALUE" } else { "OFFSET" })))
            .child(h_flex().flex_none().w(px(30.)).justify_end().when(!enumeration, |cell| cell.child(caps("SIZE"))))
            .child(
                div()
                    .flex_none()
                    .when(!enumeration, |cell| cell.w(px(90.)))
                    .when(enumeration, |cell| cell.flex_1())
                    .child(caps(if enumeration { "NAME" } else { "FIELD" })),
            )
            .when(!enumeration, |thead| thead.child(div().flex_1().child(caps("TYPE"))));
        let mono = |text: String, color: Hsla| {
            div().min_w_0().truncate().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(color).child(text)
        };
        let row = |ix: usize, first: String, size: String, name: String, ty: String| {
            h_flex()
                .id(("binary-types-layout-row", ix))
                .w_full()
                .h(px(22.))
                .px(px(6.))
                .gap(px(8.))
                .rounded(px(5.))
                .when(self.member == Some(ix), |row| row.bg(with_alpha(t.blue, 0x1f)))
                .child(div().flex_none().w(px(50.)).child(mono(first, t.text_secondary)))
                .child(h_flex().flex_none().w(px(30.)).justify_end().child(div().text_size(px(11.5)).text_color(t.text_muted).child(size)))
                .map(|row| {
                    if enumeration {
                        row.child(div().flex_1().min_w_0().child(mono(name, t.text)))
                    } else {
                        row.child(div().flex_none().w(px(90.)).child(mono(name, t.text)))
                            .child(div().flex_1().min_w_0().child(mono(ty, t.syntax.type_)))
                    }
                })
        };
        let rows: Vec<Stateful<Div>> = match layout.kind {
            TypeKind::Enum => layout
                .enumerators
                .iter()
                .enumerate()
                .map(|(ix, (name, value))| row(ix, value.to_string(), String::new(), name.clone(), String::new()))
                .collect(),
            TypeKind::Typedef => vec![row(
                usize::MAX,
                "0x000".into(),
                layout.size.map(|size| size.to_string()).unwrap_or_default(),
                layout.name.clone(),
                layout.target.clone().unwrap_or_default(),
            )],
            _ => layout
                .fields
                .iter()
                .enumerate()
                .map(|(ix, field)| {
                    let size = match (field.size, field.bits) {
                        (_, Some((_, width))) => format!("{width}b"),
                        (Some(size), None) => size.to_string(),
                        (None, None) => String::new(),
                    };
                    let ty = field.ty.replace(" [", "[");
                    row(ix, format!("0x{:03x}", field.offset), size, field.name.clone(), ty)
                })
                .collect(),
        };
        let note = match &abi {
            Some(abi) => format!("Laid out for {abi}, the binary's ABI. Change the text and the layout follows."),
            None => "Change the text and the layout follows.".to_owned(),
        };
        let button = |id: &'static str, label: &'static str, icon: Option<IconName>| {
            h_flex()
                .id(id)
                .flex_none()
                .gap(px(6.))
                .px(px(9.))
                .py(px(3.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.veil(0x24))
                .cursor_pointer()
                .hover(|button| button.bg(t.veil(0x0d)))
                .children(icon.map(|icon| Icon::new(icon).size(px(14.)).text_color(t.text_secondary)))
                .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(label))
        };
        let can_apply = layout.kind != TypeKind::Typedef || layout.target.is_some();
        column
            .child(head)
            .child(thead)
            .children(rows)
            .child(div().flex_none().h(px(8.)))
            .child(div().w_full().text_size(px(11.5)).line_height(px(17.)).text_color(t.text_muted).child(note))
            .child(div().flex_none().h(px(8.)))
            .child(
                h_flex()
                    .gap(px(8.))
                    .when(can_apply, |acts| {
                        acts.child(button("binary-types-apply-to", "Apply to…", Some(IconName::Type)).on_click(cx.listener(
                            |this, _, window, cx| {
                                if this.form.is_some() {
                                    this.form = None;
                                    cx.notify();
                                } else {
                                    this.open_form(window, cx);
                                }
                            },
                        )))
                    })
                    .child(
                        button("binary-types-remove", "Remove", None)
                            .on_click(cx.listener(|this, _, window, cx| this.remove_current(window, cx))),
                    ),
            )
            .children(self.form.clone())
            .children(
                self.message
                    .clone()
                    .map(|message| div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.yellow).child(message)),
            )
            .children(self.problems(t))
    }

    /// The mistakes in the text, under the layout.
    fn problems(&self, t: &Tokens) -> Option<Div> {
        let Check::Errors(problems) = &self.check else {
            return None;
        };
        Some(v_flex().w_full().gap(px(4.)).pt(px(6.)).children(problems.iter().take(8).map(|(line, column, message)| {
            let place = if *line == 0 { String::new() } else { format!("Line {line}, column {column}: ") };
            div().text_size(px(11.5)).line_height(px(16.)).text_color(t.error_text).child(format!("{place}{message}"))
        })))
    }
}

impl Focusable for TypesDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for TypesDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId::page(self.key, &page())
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::Braces
    }

    fn title(&self, _: &App) -> SharedString {
        "Types".into()
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text("Types")]
    }

    /// The declaration the caret is in (B4's `FILE_STATE`).
    fn chip(&self, _: &App) -> (SharedString, SharedString) {
        (self.current.clone().map_or_else(|| "Types".into(), SharedString::from), SharedString::default())
    }

    /// The bar takes the breadcrumb's place (frame B4).
    fn breadcrumb(&self, _: &App) -> bool {
        false
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(page())
    }

    fn shown(&self, _: &App) -> Shown {
        Shown {
            binary: Some(self.key),
            kind: KIND.name,
            title: "Types".into(),
            mode: Some("C declarations"),
            line: Some(self.caret.0 + 1),
            status: vec![format!("Ln {}, Col {}", self.caret.0 + 1, self.caret.1 + 1).into()],
            convention: self.abi.as_deref().map(|abi| define_types::abi_label(abi).into()),
            ..Shown::default()
        }
    }

    fn header(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        Some(self.render_bar(&tokens(cx)).into_any_element())
    }
}

impl Render for TypesDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let editor = div().flex_1().min_w_0().h_full().child(
            Editor::new(&self.editor)
                .bordered(false)
                .aria_label("Your types")
                .xsmall()
                .line_height(px(20.))
                .font_features(t.code_features())
                .h_full(),
        );
        h_flex()
            .id("binary-types-document")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(t.panel_bg)
            .items_start()
            .child(editor)
            .child(self.render_layout(&t, cx))
    }
}
