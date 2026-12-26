//! Settings › Keyboard shortcuts (frame "Dove IDE · Settings · Keyboard
//! shortcuts", and "Recording a shortcut" / "A shortcut already in use" of
//! "Settings page · interactions").
//!
//! Every action of the menus and the command list, grouped by where it
//! works, with every binding that runs it now. Clicking a row records a
//! single-key shortcut or a multi-keystroke chord (up to 4 strokes; Enter or
//! Confirm saves, Backspace pops the last stroke or removes the shortcut when
//! empty, Esc cancels, and a short settle timer auto-commits conflict-free
//! chords). Each recording lets you view and edit the focus context predicate
//! (`Workspace`, `DoveFile`, `Editor && vim_mode == normal`, `Terminal`, …),
//! and `+ Add` adds extra bindings per action.
//!
//! User edits persist atomically to `<config>/dove/keymap.jsonc` and apply
//! live via `first_run::keymap`. "Edit keymap.jsonc" opens the file directly
//! in the editor.

use std::{rc::Rc, time::Duration};

use dove_commands::{CommandInvocation, KeymapDocument};
use dove_types::KeyBindingContextPredicate as CorePredicate;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{ClosePanel, ToggleZoom},
    input::{Input, InputEvent, InputState},
    kbd::Kbd,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::{json as settings_json, rows};
use crate::kit;
use crate::{
    actions::{self, CommandGroup, secondary_name},
    first_run::keymap::{self, BINDINGS_ID, PRESET_ID, USER_META},
    panes::PaneDeps,
    settings::{
        registry::{Choice, Control, Def, Page, PageDef, Setting},
        store::{self, RowCx, Scope},
    },
    theme::{Tokens, active_theme, tokens, with_alpha},
};

pub const PAGE: PageDef = PageDef {
    id: Page::Keys,
    title: "Keyboard shortcuts",
    subtitle: "Click a shortcut to record keys or chords. Stored in keymap.jsonc.",
    icon: IconName::Keyboard,
    settings: SETTINGS,
};

const PRESETS: &[Choice] = &[
    Choice::new(Def::Str("Dove"), "Dove").desc("dove's own shortcuts."),
    Choice::new(Def::Str("VsCode"), "VS Code").desc(concat!(
        "F1 commands, ",
        secondary_name!(),
        "+Shift+E files, ",
        secondary_name!(),
        "+J terminal, on top of dove's."
    )),
    Choice::new(Def::Str("JetBrains"), "JetBrains").desc(concat!(
        secondary_name!(),
        "+Shift+A actions, ",
        secondary_name!(),
        "+Shift+N files, Alt+1 project, ",
        secondary_name!(),
        "+K commit, Shift+F10 run."
    )),
    Choice::new(Def::Str("Vim"), "Vim")
        .desc("Ctrl+W then h / j / k / l to move between panes, and v / s / q / o to split, close and zoom in files."),
];

/// Quick-pick context predicates offered while recording a shortcut.
const CONTEXT_PRESETS: &[(&str, &str)] = &[
    ("Everywhere", ""),
    ("Workspace", "Workspace"),
    ("DoveFile", "DoveFile"),
    ("Editor (normal)", "Editor && vim_mode == normal"),
    ("Terminal", "Terminal"),
    ("ProjectPanel", "ProjectPanel"),
];

/// Maximum number of keystrokes accumulated in one recorded chord.
const MAX_CHORD_STROKES: usize = 4;

/// Idle duration after the last keystroke before a conflict-free chord
/// automatically saves (pressing Enter or clicking Confirm saves immediately).
const CHORD_SETTLE_MS: u64 = 1200;

fn never(_: &App) -> bool {
    false
}

pub const SETTINGS: &[Setting] = &[
    // The whole page draws in place of this section's title.
    Setting::new(PRESET_ID, Page::Keys, "", "Start from", Def::Str("Dove"), Control::Header(render))
        .legacy("/keymap")
        .words("keyboard shortcuts keys keybindings hotkeys bindings preset vs code jetbrains vim record chord keymap")
        .on_change(keymap::sync),
    // Legacy key kept in the store for transparent migration into keymap.jsonc.
    Setting::new(BINDINGS_ID, Page::Keys, "", "Shortcuts", Def::Null, Control::Note("")).when(never).on_change(keymap::sync),
];

/// One action on the page.
struct Entry {
    group: &'static str,
    label: SharedString,
    /// Where it works, when not everywhere ("With lines selected").
    detail: Detail,
    action: Box<dyn Action>,
}

/// Where an action works, in words.
enum Detail {
    /// As the design words it (or nothing: everywhere).
    Fixed(Option<SharedString>),
    /// From where its keys hold now (a preset may move them).
    FromKeys,
}

impl Entry {
    fn new(group: &'static str, label: &str, detail: Option<&str>, action: impl Action) -> Self {
        Self {
            group,
            label: label.to_string().into(),
            detail: Detail::Fixed(detail.map(|detail| detail.to_string().into())),
            action: Box::new(action),
        }
    }

    fn name(&self) -> &'static str {
        self.action.name()
    }
}

/// The groups, in the page's order.
const GROUPS: [&str; 6] = ["Everywhere", "Editor", "Agents", "Run and debug", "Git", "Panes"];

fn group_of(group: CommandGroup) -> &'static str {
    match group {
        CommandGroup::View => "Everywhere",
        CommandGroup::File => "Editor",
        CommandGroup::Agents => "Agents",
        CommandGroup::Build => "Run and debug",
        CommandGroup::Git => "Git",
        CommandGroup::Blocks => "Panes",
    }
}

/// Where a command of the menus goes on the page: its menu's group, but
/// the View menu's pane and Git commands go with the panes and Git.
fn group_for(action: &dyn Action, group: CommandGroup) -> &'static str {
    let is = |other: &dyn Action| action.partial_eq(other);
    if is(&actions::NestOverview) || is(&actions::ToggleTerminalDock) || is(&ToggleZoom) || is(&ClosePanel) || is(&actions::ResetLayout) {
        "Panes"
    } else if is(&actions::ToggleGitPanel) || is(&actions::ShowChangesView) {
        "Git"
    } else {
        group_of(group)
    }
}

/// Where a binding's context holds, in words.
fn context_words(context: &str) -> Option<&'static str> {
    let outer = context.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')).find(|part| !part.is_empty())?;
    Some(match outer {
        "DoveFile" | "Editor" => "In a file",
        "DoveCommit" => "In the commit message",
        "DoveImage" => "On an image",
        "DoveFlowCanvas" => "On the flow canvas",
        "Terminal" => "In a terminal",
        "DoveEmptyEditor" => "With no file open",
        "DoveChanges" => "In a diff",
        "AgentsPage" => "On a card",
        "ProjectPanel" | "DoveExplorer" => "In the file tree",
        "Workspace" | "DoveWorkspace" => "In the workspace",
        _ => return None,
    })
}

/// Every action listed: the design's first, then every command the menus
/// and the command list have, each once.
fn catalogue(cx: &App) -> Vec<Entry> {
    use crate::panes::{debug, file};
    let mut entries = vec![
        Entry::new("Everywhere", "Search, run a command, or ask AI", None, actions::CommandPalette),
        Entry::new("Everywhere", "Settings", None, actions::OpenSettings),
        Entry::new("Everywhere", "Show or hide the sidebar", None, actions::ToggleSidebar),
        Entry::new("Everywhere", "Show or hide the bottom panel", None, actions::ToggleBottomPanel),
        Entry::new("Everywhere", "Show or hide the Agents panel", None, actions::ToggleAgentsPanel),
        Entry::new("Everywhere", "Maximize the Agents panel", None, actions::MaximizeAgentsPanel),
        Entry::new("Editor", "Find a file", None, actions::FileFinder),
        Entry::new("Editor", "Change these lines with AI", Some("With lines selected"), file::ChangeLines),
        Entry::new("Editor", "Go to definition", None, gpui_kit::component::input::GoToDefinition),
        Entry::new("Editor", "Rename", None, actions::RenameSymbol),
        Entry::new("Editor", "Quick fix", None, actions::QuickFix),
        Entry::new("Editor", "Keep an agent's change", Some("On an agent's change"), actions::KeepChanges),
        Entry::new("Editor", "Add the selection to the chat", Some("In a file"), file::AddToChat),
        Entry::new("Editor", "Peek the definition", Some("In a file"), file::PeekDefinition),
        Entry::new("Editor", "Peek the references", Some("In a file"), file::PeekReferences),
        Entry::new("Editor", "Peek the implementations", Some("In a file"), file::PeekImplementations),
        Entry::new("Editor", "Change every occurrence", Some("In a file"), file::ChangeAllOccurrences),
        Entry::new("Editor", "Add the next occurrence", Some("In a file"), file::AddNextOccurrence),
        Entry::new("Editor", "Comment or uncomment lines", Some("In a file"), file::ToggleLineComment),
        Entry::new("Editor", "Fold the block", Some("In a file"), file::FoldHere),
        Entry::new("Agents", "New task", None, actions::NewTask),
        Entry::new("Agents", "Allow", Some("On a card that needs you"), actions::AllowSelectedRequest),
        Entry::new("Agents", "Open the task", Some("On a card"), actions::OpenSelectedTask),
        Entry::new("Run and debug", "Run", None, actions::RunProject),
        Entry::new("Run and debug", "Add or remove a breakpoint", None, debug::ToggleBreakpoint),
        Entry::new("Run and debug", "Step over", Some("While paused"), debug::StepOver),
        Entry::new("Run and debug", "Step into", Some("While paused"), debug::StepInto),
        Entry::new("Run and debug", "Step out", Some("While paused"), debug::StepOut),
        Entry::new("Run and debug", "Start debugging, or continue", None, debug::StartDebugging),
        Entry::new("Run and debug", "Pause", Some("While debugging"), debug::PauseDebugging),
        Entry::new("Run and debug", "Stop debugging", Some("While debugging"), debug::StopDebugging),
        Entry::new("Run and debug", "Restart debugging", Some("While debugging"), debug::RestartDebugging),
    ];
    for command in actions::commands("", &active_theme(cx), true, true) {
        let name = command.action.name();
        if entries.iter().any(|entry| entry.name() == name) || keymap::is_alias(name) || cx.build_action(name, None).is_err() {
            continue;
        }
        entries.push(Entry {
            group: group_for(&*command.action, command.group),
            label: command.label.clone(),
            detail: Detail::FromKeys,
            action: command.action.boxed_clone(),
        });
    }
    entries
}

/// One active binding for an action as shown on the Keyboard shortcuts page.
#[derive(Clone)]
struct ShownBinding {
    /// GPUI syntax ("ctrl-k ctrl-s"), for comparing and persistence.
    keys: String,
    /// Individual strokes, each broken into key chips (`[["Ctrl", "K"], ["Ctrl", "S"]]`).
    strokes: Vec<Vec<SharedString>>,
    /// Focus context predicate string, if scoped.
    context: Option<String>,
    /// True when this binding comes from user `keymap.jsonc` (`USER_META`).
    from_user: bool,
}

impl ShownBinding {
    fn all_chips(&self) -> Vec<SharedString> {
        self.strokes.iter().flat_map(|s| s.iter().cloned()).collect()
    }
}

/// Collect every active binding currently targeting `action`, deduplicated by
/// `(keys, context)` with user bindings taking precedence.
fn active_bindings(action: &dyn Action, keymap: &gpui_kit::Keymap, cx: &App) -> Vec<ShownBinding> {
    let mut out: Vec<ShownBinding> = Vec::new();
    for binding in keymap.bindings_for_action(action) {
        let keys = keymap::keys_of(binding, cx);
        let context = binding.predicate().map(|p| p.to_string());
        let strokes = binding.keystrokes().iter().map(|ks| Kbd::parts(ks.inner()).into_vec()).collect();
        let from_user = binding.meta() == Some(USER_META);
        if let Some(existing) = out.iter_mut().find(|b| b.keys == keys && b.context == context) {
            existing.from_user |= from_user;
        } else {
            out.push(ShownBinding { keys, strokes, context, from_user });
        }
    }
    out
}

/// An entry with all of its active bindings.
struct Shown<'a> {
    entry: &'a Entry,
    bindings: Vec<ShownBinding>,
    /// Flat list of chips for search matching.
    chips: Vec<SharedString>,
    /// Primary context shown when not recording.
    context: Option<String>,
    /// Where it works, in words.
    detail: Option<SharedString>,
    changed: bool,
}

fn shown<'a>(entries: &'a [Entry], doc: &KeymapDocument, cx: &App) -> Vec<Shown<'a>> {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    entries
        .iter()
        .map(|entry| {
            let bindings = active_bindings(&*entry.action, &keymap, cx);
            let chips: Vec<SharedString> = if !bindings.is_empty() {
                bindings.iter().flat_map(ShownBinding::all_chips).collect()
            } else {
                crate::palette::keys_for(&*entry.action, cx)
                    .map(|keys| keys.split(' ').map(|part| SharedString::from(part.to_string())).collect())
                    .unwrap_or_default()
            };
            let primary_context = bindings.iter().find(|b| b.context.is_none()).or_else(|| bindings.last()).and_then(|b| b.context.clone());
            let detail = match &entry.detail {
                Detail::Fixed(detail) => detail.clone(),
                Detail::FromKeys => primary_context.as_deref().and_then(context_words).map(SharedString::from),
            };
            Shown { entry, bindings, chips, context: primary_context, detail, changed: doc.touches_action(entry.name()) }
        })
        .collect()
}

/// The other entry with `keys` where `context` holds too, if any.
fn holder<'a>(shown: &'a [Shown<'a>], name: &str, keys: &str, context: Option<&str>) -> Option<&'a Shown<'a>> {
    shown.iter().find(|other| {
        other.entry.name() != name
            && other.bindings.iter().any(|b| b.keys == keys && keymap::contexts_overlap(context, b.context.as_deref()))
    })
}

/// Whether `shown` matches `query`: keys in a row of its shortcut ("ctrl
/// n"), or every word in its name, where it works, its context, or its group.
fn matches(shown: &Shown, query: &str) -> bool {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return true;
    }
    let keys: Vec<String> = shown.chips.iter().map(|chip| chip.to_lowercase()).collect();
    if keys.windows(words.len()).any(|run| run.iter().zip(&words).all(|(key, word)| key == word)) {
        return true;
    }
    let contexts: String = shown.bindings.iter().filter_map(|b| b.context.as_deref()).collect::<Vec<_>>().join(" ");
    let text =
        format!("{} {} {} {}", shown.entry.label, shown.detail.as_deref().unwrap_or_default(), shown.entry.group, contexts).to_lowercase();
    words.iter().all(|word| text.contains(word))
}

/// Whether a recording session replaces an action's bindings or adds an extra one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum RecordMode {
    #[default]
    Replace,
    Add,
}

/// Pure, unit-tested state machine for multi-keystroke chord recording.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ChordRecorder {
    strokes: Vec<Keystroke>,
    generation: u64,
}

/// Outcome of feeding one keystroke into [`ChordRecorder`].
#[derive(Clone, Debug, Eq, PartialEq)]
enum RecorderStep {
    Ignored,
    Buffered { generation: u64 },
    Cancel,
    Unbind,
    Confirm,
}

const MODIFIER_KEYS: [&str; 6] = ["control", "shift", "alt", "platform", "function", "fn"];

impl ChordRecorder {
    fn clear(&mut self) {
        self.strokes.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    fn is_empty(&self) -> bool {
        self.strokes.is_empty()
    }

    fn push(&mut self, keystroke: &Keystroke) -> RecorderStep {
        if MODIFIER_KEYS.contains(&keystroke.key.as_str()) {
            return RecorderStep::Ignored;
        }
        let plain = !keystroke.modifiers.modified();
        if plain && keystroke.key == "escape" {
            self.clear();
            return RecorderStep::Cancel;
        }
        if plain && keystroke.key == "backspace" {
            if self.strokes.pop().is_some() {
                self.generation = self.generation.wrapping_add(1);
                return RecorderStep::Buffered { generation: self.generation };
            }
            return RecorderStep::Unbind;
        }
        if plain && keystroke.key == "enter" && !self.strokes.is_empty() {
            self.generation = self.generation.wrapping_add(1);
            return RecorderStep::Confirm;
        }
        if self.strokes.len() >= MAX_CHORD_STROKES {
            return RecorderStep::Ignored;
        }
        self.strokes.push(keystroke.clone());
        self.generation = self.generation.wrapping_add(1);
        RecorderStep::Buffered { generation: self.generation }
    }

    fn format_keys(&self, os: OperatingSystem) -> String {
        self.strokes.iter().map(|ks| ks.unparse(os)).collect::<Vec<_>>().join(" ")
    }

    fn stroke_chips(&self) -> Vec<Vec<SharedString>> {
        self.strokes.iter().map(|ks| Kbd::parts(ks).into_vec()).collect()
    }
}

/// Conflict or plain-text warning for the currently buffered chord.
#[derive(Clone)]
struct PendingWarning {
    keys: String,
    strokes: Vec<Vec<SharedString>>,
    /// The action that already owns these keys, or `None` when the chord would
    /// swallow typed text in an unscoped context.
    other: Option<(&'static str, SharedString)>,
}

/// The page's own state.
#[derive(Default)]
struct KeysUi {
    only_changed: bool,
    /// The action whose keys are being recorded.
    recording: Option<&'static str>,
    record_mode: RecordMode,
    recorder: ChordRecorder,
    pending: Option<PendingWarning>,
    save_error: Option<SharedString>,
    search: Option<Entity<InputState>>,
    context_input: Option<Entity<InputState>>,
    rec_focus: Option<FocusHandle>,
    entries: Option<Rc<Vec<Entry>>>,
    _intercept: Option<Subscription>,
    _search_events: Option<Subscription>,
    _context_events: Option<Subscription>,
}

impl Global for KeysUi {}

fn current_context_text(cx: &App) -> Option<String> {
    let input = cx.try_global::<KeysUi>()?.context_input.as_ref()?;
    let trimmed = input.read(cx).value().trim().to_owned();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn validate_context_text(ctx: Option<&str>) -> Option<String> {
    let raw = ctx?.trim();
    if raw.is_empty() {
        return None;
    }
    CorePredicate::parse(raw).err().map(|e| e.to_string())
}

fn load_doc_for_edit(cx: &mut App) -> Option<KeymapDocument> {
    match keymap::load_user_keymap_document() {
        Ok(doc) => {
            cx.default_global::<KeysUi>().save_error = None;
            Some(doc)
        }
        Err(err) => {
            log::warn!("refusing to overwrite keymap.jsonc while it has errors: {err:#}");
            cx.default_global::<KeysUi>().save_error =
                Some(format!("Could not save shortcut — fix syntax errors in keymap.jsonc first: {err}").into());
            cx.refresh_windows();
            None
        }
    }
}

fn save_edited_doc(doc: &KeymapDocument, cx: &mut App) {
    match keymap::save_user_keymap_document(doc, cx) {
        Ok(()) => {
            cx.default_global::<KeysUi>().save_error = None;
        }
        Err(err) => {
            log::warn!("could not save keymap.jsonc: {err:#}");
            cx.default_global::<KeysUi>().save_error = Some(format!("Could not save keymap.jsonc: {err}").into());
            cx.refresh_windows();
        }
    }
}

/// Save a new chord for `name` into `<config>/dove/keymap.jsonc`.
fn commit_binding(
    name: &'static str,
    keys: String,
    context: Option<String>,
    mode: RecordMode,
    take_other: Option<&'static str>,
    cx: &mut App,
) {
    let Some(mut doc) = load_doc_for_edit(cx) else {
        return;
    };
    let own: Vec<(String, Option<String>)> = {
        let keymap_rc = cx.key_bindings();
        let keymap_ref = keymap_rc.borrow();
        keymap::own_bindings(name, &keymap_ref).iter().map(|b| (keymap::keys_of(b, cx), b.predicate().map(|p| p.to_string()))).collect()
    };

    if let Some(other) = take_other {
        unbind_action_in_doc(&mut doc, other, cx);
    }

    if mode == RecordMode::Replace {
        doc.remove_action_bindings(name);
        // Unbind default triggers unless they exactly match the new `(keys, context)`.
        for (def_keys, def_ctx) in &own {
            if *def_keys != keys || *def_ctx != context {
                doc.unbind_key(def_ctx.as_deref(), def_keys, Some(name));
            }
        }
        // If replacing back to the single default binding unchanged, no entry needed.
        if own.len() == 1 && own[0].0 == keys && own[0].1 == context {
            doc.remove_action_bindings(name);
        } else {
            doc.upsert_binding(context.as_deref(), &keys, CommandInvocation::new(name));
        }
    } else {
        doc.upsert_binding(context.as_deref(), &keys, CommandInvocation::new(name));
    }

    save_edited_doc(&doc, cx);
}

/// Unbind every default and user trigger for `name` in `doc`.
fn unbind_action_in_doc(doc: &mut KeymapDocument, name: &str, cx: &App) {
    doc.remove_action_bindings(name);
    let keymap_rc = cx.key_bindings();
    let keymap_ref = keymap_rc.borrow();
    for binding in keymap::own_bindings(name, &keymap_ref) {
        let def_keys = keymap::keys_of(&binding, cx);
        let def_ctx = binding.predicate().map(|p| p.to_string());
        doc.unbind_key(def_ctx.as_deref(), &def_keys, Some(name));
    }
}

fn unbind_action(name: &'static str, cx: &mut App) {
    let Some(mut doc) = load_doc_for_edit(cx) else {
        return;
    };
    unbind_action_in_doc(&mut doc, name, cx);
    save_edited_doc(&doc, cx);
}

fn remove_single_user_binding(context: Option<String>, keys: String, cx: &mut App) {
    let Some(mut doc) = load_doc_for_edit(cx) else {
        return;
    };
    if doc.remove_binding(context.as_deref(), &keys) {
        save_edited_doc(&doc, cx);
    }
}

fn reset(name: &'static str, cx: &mut App) {
    let Some(mut doc) = load_doc_for_edit(cx) else {
        return;
    };
    if doc.remove_action_bindings(name) {
        save_edited_doc(&doc, cx);
    }
}

fn stop_recording(cx: &mut App) {
    let ui = cx.default_global::<KeysUi>();
    ui.recording = None;
    ui.recorder.clear();
    ui.pending = None;
    cx.refresh_windows();
}

fn start_recording(name: &'static str, mode: RecordMode, initial_context: Option<String>, window: &mut Window, cx: &mut App) {
    let default_ctx = initial_context.or_else(|| own_context(name, cx)).unwrap_or_default();
    let (ctx_input, focus) = {
        let ui = cx.default_global::<KeysUi>();
        ui.recording = Some(name);
        ui.record_mode = mode;
        ui.recorder.clear();
        ui.pending = None;
        (ui.context_input.clone(), ui.rec_focus.clone())
    };
    if let Some(ctx_input) = ctx_input {
        ctx_input.update(cx, |input, cx| input.set_value(default_ctx, window, cx));
    }
    if let Some(focus) = focus {
        focus.focus(window, cx);
    }
    cx.refresh_windows();
}

/// Ctrl K's Ctrl Enter on a command ("change its key"), once this page
/// shows: the page searched for the command (`label`), recording new keys
/// for its action (`name`) when the page lists it.
pub fn change_key(name: &str, label: &str, window: &mut Window, cx: &mut App) {
    ensure_ui(window, cx);
    let ui = cx.default_global::<KeysUi>();
    let listed = ui.entries.as_ref().and_then(|entries| entries.iter().find(|entry| entry.name() == name).map(Entry::name));
    let search = ui.search.clone();
    if let Some(search) = search {
        search.update(cx, |search, cx| search.set_value(label.to_string(), window, cx));
    }
    match listed {
        Some(name) => start_recording(name, RecordMode::Replace, None, window, cx),
        None => cx.refresh_windows(),
    }
}

/// The keys of an entry's recorded context: where its own bindings hold.
fn own_context(name: &str, cx: &App) -> Option<String> {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let own = keymap::own_bindings(name, &keymap);
    if own.is_empty() || own.iter().any(|binding| binding.predicate().is_none()) {
        return None;
    }
    own.iter().filter_map(KeyBinding::predicate).map(|predicate| predicate.to_string()).min_by_key(String::len)
}

/// Evaluate whether the current buffered chord has a conflict or plain-text
/// warning in `context`.
fn check_chord_warning(name: &'static str, recorder: &ChordRecorder, context: Option<&str>, cx: &App) -> Option<PendingWarning> {
    if recorder.is_empty() {
        return None;
    }
    let keys = recorder.format_keys(cx.platform_info().os);
    let strokes = recorder.stroke_chips();
    let entries = cx.try_global::<KeysUi>()?.entries.clone()?;
    let doc = keymap::user_keymap_document();
    let all = shown(&entries, &doc, cx);
    if let Some(other) = holder(&all, name, &keys, context) {
        return Some(PendingWarning { keys, strokes, other: Some((other.entry.name(), other.entry.label.clone())) });
    }
    // Single unmodified text key in an unscoped context would block typing.
    if context.is_none() && recorder.strokes.len() == 1 && types_text(&recorder.strokes[0]) {
        return Some(PendingWarning { keys, strokes, other: None });
    }
    None
}

/// Confirm and save the currently buffered chord (via Enter, Confirm button, or
/// settle timer).
fn confirm_buffered(force: bool, cx: &mut App) {
    let (recording, mode, recorder) = {
        let ui = cx.default_global::<KeysUi>();
        (ui.recording, ui.record_mode, ui.recorder.clone())
    };
    let Some(name) = recording else {
        return;
    };
    if recorder.is_empty() {
        return;
    }
    let context = current_context_text(cx);
    if validate_context_text(context.as_deref()).is_some() {
        cx.refresh_windows();
        return;
    }
    if !force && let Some(warning) = check_chord_warning(name, &recorder, context.as_deref(), cx) {
        cx.default_global::<KeysUi>().pending = Some(warning);
        cx.refresh_windows();
        return;
    }
    let keys = recorder.format_keys(cx.platform_info().os);
    stop_recording(cx);
    commit_binding(name, keys, context, mode, None, cx);
}

/// Arm the automatic settle timer for `generation`.
fn schedule_settle(generation: u64, cx: &mut App) {
    cx.spawn(async move |cx| {
        smol::Timer::after(Duration::from_millis(CHORD_SETTLE_MS)).await;
        cx.update(|cx| {
            let should_commit = {
                let ui = cx.default_global::<KeysUi>();
                ui.recording.is_some()
                    && ui.recorder.generation == generation
                    && !ui.recorder.is_empty()
                    && ui.pending.is_none()
                    && validate_context_text(current_context_text(cx).as_deref()).is_none()
            };
            if should_commit {
                confirm_buffered(false, cx);
            }
        });
    })
    .detach();
}

/// A key pressed while recording.
fn recorded(name: &'static str, keystroke: &Keystroke, cx: &mut App) {
    let step = cx.default_global::<KeysUi>().recorder.push(keystroke);
    match step {
        RecorderStep::Ignored => {}
        RecorderStep::Cancel => stop_recording(cx),
        RecorderStep::Unbind => {
            stop_recording(cx);
            unbind_action(name, cx);
        }
        RecorderStep::Confirm => {
            confirm_buffered(false, cx);
        }
        RecorderStep::Buffered { generation } => {
            let recorder = cx.default_global::<KeysUi>().recorder.clone();
            let context = current_context_text(cx);
            let warning = check_chord_warning(name, &recorder, context.as_deref(), cx);
            let has_warning = warning.is_some();
            cx.default_global::<KeysUi>().pending = warning;
            if !recorder.is_empty() && !has_warning {
                schedule_settle(generation, cx);
            }
            cx.refresh_windows();
        }
    }
}

/// F1 to F24.
fn function_key(key: &str) -> bool {
    key.len() > 1 && key.starts_with('f') && key[1..].chars().all(|ch| ch.is_ascii_digit())
}

/// Whether `keystroke` is one you type or move the caret with: no Ctrl,
/// Alt or Cmd, and not a function key.
fn types_text(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    !(modifiers.control || modifiers.alt || modifiers.platform) && !function_key(&keystroke.key)
}

/// Whether a key pressed in the search looks for a shortcut rather than
/// typing: with Ctrl, Alt or Cmd (not the field's own editing keys), or a
/// function key.
fn is_shortcut(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    if MODIFIER_KEYS.contains(&keystroke.key.as_str()) {
        return false;
    }
    let function_key = function_key(&keystroke.key);
    let editing = (modifiers.control || modifiers.platform)
        && !modifiers.alt
        && !modifiers.shift
        && ["a", "c", "v", "x", "z", "y", "backspace", "delete", "left", "right", "home", "end"].contains(&keystroke.key.as_str());
    function_key || ((modifiers.control || modifiers.alt || modifiers.platform) && !editing)
}

/// Keys pressed anywhere: while recording they accumulate into a chord (no
/// action runs); in the search they look the shortcut up.
fn intercept(event: &KeystrokeEvent, window: &mut Window, cx: &mut App) {
    let Some(ui) = cx.try_global::<KeysUi>() else { return };
    let keystroke = &event.keystroke;
    if let Some(name) = ui.recording
        && ui.rec_focus.as_ref().is_some_and(|focus| focus.is_focused(window))
    {
        if MODIFIER_KEYS.contains(&keystroke.key.as_str()) {
            return;
        }
        cx.stop_propagation();
        recorded(name, keystroke, cx);
        return;
    }
    let Some(search) = ui.search.clone() else { return };
    if search.read(cx).focus_handle(cx).is_focused(window) && is_shortcut(keystroke) {
        cx.stop_propagation();
        let text: String = Kbd::parts(keystroke).join(" ");
        search.update(cx, |search, cx| search.set_value(text, window, cx));
        cx.refresh_windows();
    }
}

/// One key chip: `conflict` draws it in yellow.
fn chip(text: SharedString, conflict: bool, t: &Tokens) -> Div {
    let (fill, line, ink) = if conflict {
        (with_alpha(t.yellow, 0x24), with_alpha(t.yellow, 0x80), t.yellow)
    } else {
        (t.border_subtle, t.border_default, t.text)
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(px(6.))
        .h(px(19.))
        .rounded(px(4.))
        .bg(fill)
        .border_1()
        .border_color(line)
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(ink)
        .child(text)
}

/// Render a single-stroke or multi-stroke chord (`Ctrl` `K`  `Ctrl` `S`) with
/// subtle separation between strokes.
fn chord_pills(strokes: &[Vec<SharedString>], conflict: bool, t: &Tokens) -> Div {
    let mut row = div().flex().flex_none().items_center().gap(px(6.));
    for (idx, stroke) in strokes.iter().enumerate() {
        if idx > 0 {
            row = row.child(div().text_size(px(10.5)).text_color(t.text_faint).child("›"));
        }
        row = row
            .child(div().flex().flex_none().items_center().gap(px(3.)).children(stroke.iter().map(|text| chip(text.clone(), conflict, t))));
    }
    row
}

/// Format a chord's strokes as human-readable text ("Ctrl K › Ctrl S").
fn chord_words(strokes: &[Vec<SharedString>]) -> String {
    strokes.iter().map(|s| s.iter().map(SharedString::as_ref).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(" › ")
}

/// The box keys are pressed into: shows buffered chord pills (up to 4 strokes)
/// alongside live held modifiers and an explicit Confirm button.
fn record_box(recorder: &ChordRecorder, pending: Option<&PendingWarning>, window: &Window, cx: &App) -> Div {
    let t = tokens(cx);
    let focus = cx.try_global::<KeysUi>().and_then(|ui| ui.rec_focus.clone());
    let has_strokes = !recorder.is_empty();
    let is_conflict = pending.is_some();

    let held = window.modifiers();
    let held_names: Vec<&str> = [
        (held.control, "Ctrl"),
        (held.alt, "Alt"),
        (held.shift, "Shift"),
        (held.platform, if cfg!(target_os = "macos") { "Cmd" } else { "Win" }),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();

    let mut box_el = div()
        .id("keys-chord-capture")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .py(px(3.))
        .min_h(px(28.))
        .rounded(px(6.))
        .bg(t.input_bg)
        .border(px(1.5))
        .border_color(if is_conflict { t.yellow } else { t.blue })
        .cursor_text()
        .when_some(focus.clone(), |this, focus| {
            let click_focus = focus.clone();
            this.track_focus(&focus).on_click(move |_, window, cx| click_focus.focus(window, cx))
        })
        .on_modifiers_changed(|_, _, cx| cx.refresh_windows());
    if has_strokes {
        let strokes = recorder.stroke_chips();
        box_el = box_el.child(chord_pills(&strokes, is_conflict, &t));
        if recorder.strokes.len() < MAX_CHORD_STROKES && !is_conflict {
            box_el = box_el.child(
                div()
                    .text_size(px(11.))
                    .line_height(px(14.))
                    .text_color(t.text_faint)
                    .child(format!("({}/{MAX_CHORD_STROKES})", recorder.strokes.len())),
            );
        }
    } else {
        box_el = box_el
            .child(div().size(px(7.)).rounded_full().bg(t.red))
            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child("Press keys or chord"));
    }

    if !held_names.is_empty() {
        box_el = box_el.children(held_names.into_iter().map(|name| {
            div()
                .flex_none()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(t.surface_active)
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .line_height(px(15.))
                .text_color(t.text)
                .child(name)
        }));
    }

    let mut wrapper = div().flex().flex_none().items_center().gap(px(6.)).child(box_el);
    if has_strokes && !is_conflict {
        wrapper = wrapper.child(kit::primary_button("keys-confirm-chord", "Confirm", &t, |_, cx| {
            confirm_buffered(false, cx);
        }));
    }
    wrapper
}

/// Inline context predicate editor shown inside the active recording row.
fn context_editor(ctx_input: &Entity<InputState>, t: &Tokens, cx: &App) -> Div {
    let current = ctx_input.read(cx).value().trim().to_string();
    let ctx_error = validate_context_text((!current.is_empty()).then_some(current.as_str()));

    let preset_chips = div().flex().flex_wrap().items_center().gap(px(4.)).children(CONTEXT_PRESETS.iter().map(|(label, expr)| {
        let active = current == *expr;
        let expr_owned = (*expr).to_owned();
        let input_clone = ctx_input.clone();
        div()
            .id(ElementId::Name(format!("keys-ctx-preset-{label}").into()))
            .cursor_pointer()
            .px(px(6.))
            .py(px(2.))
            .rounded(px(4.))
            .bg(if active { with_alpha(t.blue, 0x26) } else { t.surface_subtle })
            .border_1()
            .border_color(if active { with_alpha(t.blue, 0x80) } else { t.border_subtle })
            .text_size(px(11.))
            .line_height(px(14.))
            .text_color(if active { t.blue } else { t.text_muted })
            .hover(|this| this.bg(t.surface_hover))
            .on_click(move |_, window, cx| {
                input_clone.update(cx, |input, cx| input.set_value(expr_owned.clone(), window, cx));
                if let Some(focus) = cx.default_global::<KeysUi>().rec_focus.clone() {
                    focus.focus(window, cx);
                }
                if let Some(name) = cx.default_global::<KeysUi>().recording {
                    let recorder = cx.default_global::<KeysUi>().recorder.clone();
                    let ctx = (!expr_owned.is_empty()).then_some(expr_owned.as_str());
                    cx.default_global::<KeysUi>().pending = check_chord_warning(name, &recorder, ctx, cx);
                }
                cx.refresh_windows();
            })
            .child(*label)
    }));

    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .pt(px(4.))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child("Context"))
                .child(
                    div()
                        .w(px(240.))
                        .h(px(24.))
                        .px(px(7.))
                        .rounded(px(5.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(if ctx_error.is_some() { t.red } else { t.border_default })
                        .flex()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(Input::new(ctx_input).appearance(false).px_0().py_0().text_size(px(11.5)))),
                )
                .child(preset_chips),
        )
        .when_some(ctx_error, |this, err| {
            this.child(div().text_size(px(11.)).line_height(px(14.)).text_color(t.red).child(format!("Invalid context predicate: {err}")))
        })
}

/// One action's row.
fn entry_row(
    shown: &Shown,
    all: &[Shown],
    recording: Option<&'static str>,
    recorder: &ChordRecorder,
    pending: Option<&PendingWarning>,
    ctx_input: Option<&Entity<InputState>>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let name = shown.entry.name();
    let label: SharedString = shown.entry.label.clone();
    if recording == Some(name) {
        let mode = cx.try_global::<KeysUi>().map(|ui| ui.record_mode).unwrap_or_default();
        let under: AnyElement = match pending {
            Some(pending) => {
                let keys_words = chord_words(&pending.strokes);
                let use_label = format!("Use it for {label}");
                let take_keys = pending.keys.clone();
                let take_other = pending.other.as_ref().map(|(other_name, _)| *other_name);
                let (warning, after, take_label) = match &pending.other {
                    Some((_, other_label)) => (
                        format!("{keys_words} is already {other_label}."),
                        format!("{other_label} would then have no shortcut."),
                        use_label,
                    ),
                    None => (
                        format!("{keys_words} alone would run {label} everywhere, even while you type."),
                        format!(
                            "Keep pressing keys for a chord, add Ctrl/Alt/{}, or pick a context below.",
                            if cfg!(target_os = "macos") { "Cmd" } else { "Win" }
                        ),
                        "Use it anyway".to_owned(),
                    ),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pt(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.yellow))
                            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.yellow).child(warning)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(23.))
                            .gap(px(6.))
                            .child(kit::primary_button("keys-take", take_label, &t, move |_, cx| {
                                let context = current_context_text(cx);
                                if validate_context_text(context.as_deref()).is_some() {
                                    return;
                                }
                                stop_recording(cx);
                                commit_binding(name, take_keys.clone(), context, mode, take_other, cx);
                            }))
                            .child(kit::outline_button("keys-pick-another", "Clear chord", &t, |window, cx| {
                                let ui = cx.default_global::<KeysUi>();
                                ui.recorder.clear();
                                ui.pending = None;
                                if let Some(focus) = ui.rec_focus.clone() {
                                    focus.focus(window, cx);
                                }
                                cx.refresh_windows();
                            })),
                    )
                    .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(after))
                    .into_any_element()
            }
            None => {
                let hint = if recorder.is_empty() {
                    "Press 1–4 keystrokes for a chord · Backspace unbinds · Esc cancels"
                } else {
                    "Press another key to extend chord · Enter saves now · Backspace pops last key · Esc cancels"
                };
                div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(hint).into_any_element()
            }
        };

        let left = div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(div().flex().items_center().gap(px(6.)).child(kit::label(label, &t)).when(mode == RecordMode::Add, |this| {
                this.child(
                    div()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(with_alpha(t.blue, 0x1f))
                        .text_size(px(10.5))
                        .text_color(t.blue)
                        .child("Adding binding"),
                )
            }))
            .child(under)
            .when_some(ctx_input, |this, input| this.child(context_editor(input, &t, cx)));

        return div()
            .id(ElementId::Name(format!("keys-rec-{name}").into()))
            .bg(with_alpha(t.blue, 0x0f))
            .on_mouse_down_out(|_, _, cx| stop_recording(cx))
            .child(kit::row(left, Some(record_box(recorder, pending, window, cx).into_any_element())))
            .into_any_element();
    }

    let conflict = shown
        .changed
        .then(|| shown.bindings.iter().find_map(|b| holder(all, name, &b.keys, b.context.as_deref())))
        .flatten()
        .map(|other| other.entry.label.clone());
    let group: SharedString = format!("keys-row-{name}").into();
    let label_line = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .when(shown.changed, |this| this.child(rows::changed_dot(&t)))
        .child(kit::label(label, &t))
        .when_some(conflict.clone(), |this, other| {
            this.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.yellow))
                    .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.yellow).child(format!("Also used by {other}"))),
            )
        })
        .child(
            kit::link(ElementId::Name(format!("keys-add-{name}").into()), "+ Add", 11.5, &t, move |window, cx| {
                start_recording(name, RecordMode::Add, None, window, cx);
            })
            .invisible()
            .group_hover(group.clone(), |this| this.visible()),
        )
        .when(shown.changed, |this| {
            this.child(
                kit::link(ElementId::Name(format!("keys-reset-{name}").into()), "Reset", 11.5, &t, move |_, cx| reset(name, cx))
                    .invisible()
                    .group_hover(group.clone(), |this| this.visible()),
            )
        });

    let detail = shown.detail.clone();
    let show_context_badges = shown.bindings.len() > 1 || shown.bindings.iter().any(|b| b.from_user && b.context.is_some());

    let keys: AnyElement = if shown.bindings.is_empty() && shown.chips.is_empty() {
        div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_faint).child("No shortcut").into_any_element()
    } else if shown.bindings.is_empty() {
        chord_pills(std::slice::from_ref(&shown.chips), conflict.is_some(), &t).into_any_element()
    } else {
        let mut stack = div().flex().flex_col().items_end().gap(px(4.));
        for (idx, binding) in shown.bindings.iter().enumerate() {
            let row_conflict = shown.changed && holder(all, name, &binding.keys, binding.context.as_deref()).is_some();
            let rm_ctx = binding.context.clone();
            let rm_keys = binding.keys.clone();
            let mut item = div().flex().items_center().gap(px(6.));
            if show_context_badges && let Some(ctx) = &binding.context {
                item = item.child(
                    div()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(t.surface_subtle)
                        .font_family(t.mono_font.clone())
                        .text_size(px(10.5))
                        .line_height(px(13.))
                        .text_color(t.text_muted)
                        .child(ctx.clone()),
                );
            }
            item = item.child(chord_pills(&binding.strokes, row_conflict, &t));
            if binding.from_user && shown.bindings.len() > 1 {
                item = item.child(
                    div()
                        .id(ElementId::Name(format!("keys-rm-{name}-{idx}").into()))
                        .cursor_pointer()
                        .px(px(4.))
                        .rounded(px(3.))
                        .text_size(px(11.))
                        .text_color(t.text_faint)
                        .hover(|this| this.text_color(t.red).bg(t.surface_hover))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            remove_single_user_binding(rm_ctx.clone(), rm_keys.clone(), cx);
                        })
                        .child("×"),
                );
            }
            stack = stack.child(item);
        }
        stack.into_any_element()
    };

    let row_ctx = shown.context.clone();
    div()
        .id(ElementId::Name(format!("keys-{name}").into()))
        .group(group)
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_subtle))
        .on_click(move |_, window, cx| start_recording(name, RecordMode::Replace, row_ctx.clone(), window, cx))
        .child(kit::row(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(label_line)
                .when_some(detail, |this, detail| this.child(kit::description(detail, &t))),
            Some(keys),
        ))
        .into_any_element()
}

/// The search, "Start from", "Only changed", and "Edit keymap.jsonc".
fn tools(search: &Entity<InputState>, only_changed: bool, t: &Tokens, cx: &App) -> Div {
    let preset = store::value(PRESET_ID, None);
    let on_pick: kit::OnPick =
        Rc::new(|value: Value, _: bool, _: &mut Window, cx: &mut App| store::set(PRESET_ID, &Scope::User, Some(value), cx));
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(10.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_1()
                .min_w(px(180.))
                .max_w(px(280.))
                .items_center()
                .gap(px(7.))
                .h(px(30.))
                .px(px(10.))
                .rounded(px(7.))
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.border_subtle)
                .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_faint))
                .child(div().flex_1().min_w_0().child(Input::new(search).appearance(false).px_0().py_0().text_size(px(12.5)))),
        )
        .child(div().flex_1())
        .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child("Start from"))
        .child(kit::select("keys-preset", PRESETS, &preset, None, t, cx, on_pick))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .child(kit::toggle("keys-only-changed", only_changed, t, |on, _, cx| {
                    cx.default_global::<KeysUi>().only_changed = on;
                    cx.refresh_windows();
                }))
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child("Only changed")),
        )
        .child(kit::outline_button("keys-import-zed-keymap", "Import Zed keymap\u{2026}", t, |window, cx| {
            window.dispatch_action(Box::new(crate::actions::ImportZedKeymap), cx);
        }))
        .child(kit::outline_button("keys-edit-keymap-jsonc", "Edit keymap.jsonc", t, |window, cx| {
            if let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) {
                window.defer(cx, move |window, cx| settings_json::open_keymap(&workspace, window, cx));
            }
        }))
}

/// Make the page's state the first time it shows: the search field, the
/// context predicate field, the recording focus, the list and the key interceptor.
fn ensure_ui(window: &mut Window, cx: &mut App) {
    if cx.default_global::<KeysUi>().search.is_some() {
        return;
    }
    let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search actions or press keys"));
    let events = cx.subscribe(&search, |_, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            cx.refresh_windows();
        }
    });
    let context_input = cx.new(|cx| InputState::new(window, cx).placeholder("Everywhere (optional context predicate)"));
    let context_events = cx.subscribe(&context_input, |_, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            if let Some(name) = cx.default_global::<KeysUi>().recording {
                let recorder = cx.default_global::<KeysUi>().recorder.clone();
                let ctx = current_context_text(cx);
                cx.default_global::<KeysUi>().pending = check_chord_warning(name, &recorder, ctx.as_deref(), cx);
            }
            cx.refresh_windows();
        }
    });
    let focus = cx.focus_handle();
    let intercept = cx.intercept_keystrokes(intercept);
    let entries = Rc::new(catalogue(cx));
    let ui = cx.default_global::<KeysUi>();
    ui.search = Some(search);
    ui.context_input = Some(context_input);
    ui.rec_focus = Some(focus);
    ui.entries = Some(entries);
    ui._intercept = Some(intercept);
    ui._search_events = Some(events);
    ui._context_events = Some(context_events);
}

/// The page under its header: the tools, then each group's actions.
fn render(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    if row.in_search {
        let preset = store::value(PRESET_ID, None);
        let on_pick: kit::OnPick =
            Rc::new(|value: Value, _: bool, _: &mut Window, cx: &mut App| store::set(PRESET_ID, &Scope::User, Some(value), cx));
        return div()
            .flex()
            .items_center()
            .gap(px(16.))
            .w_full()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(kit::label("Start from", &t))
                    .child(kit::description("The shortcuts every action starts with. Yours in keymap.jsonc stay on top.", &t)),
            )
            .child(kit::select("keys-preset-found", PRESETS, &preset, None, &t, cx, on_pick))
            .into_any_element();
    }
    ensure_ui(window, cx);
    let ui = cx.default_global::<KeysUi>();
    let (Some(search), Some(entries)) = (ui.search.clone(), ui.entries.clone()) else {
        return div().into_any_element();
    };
    let only_changed = ui.only_changed;
    let recording = ui.recording;
    let recorder = ui.recorder.clone();
    let pending = ui.pending.clone();
    let save_error = ui.save_error.clone();
    let ctx_input = ui.context_input.clone();
    let keymap_error =
        save_error.or_else(|| keymap::user_keymap_error().map(|err| format!("keymap.jsonc has a syntax error: {err}").into()));
    let query = search.read(cx).value().trim().to_string();
    let doc = keymap::user_keymap_document();
    let all = shown(&entries, &doc, cx);
    let mut sections: Vec<AnyElement> = Vec::new();
    for group in GROUPS {
        let rows: Vec<AnyElement> = all
            .iter()
            .filter(|shown| shown.entry.group == group)
            .filter(|shown| !only_changed || shown.changed || recording == Some(shown.entry.name()))
            .filter(|shown| query.is_empty() || matches(shown, &query) || recording == Some(shown.entry.name()))
            .map(|shown| entry_row(shown, &all, recording, &recorder, pending.as_ref(), ctx_input.as_ref(), window, cx))
            .collect();
        if !rows.is_empty() {
            sections.push(kit::section(group, kit::card(rows, &t), &t).into_any_element());
        }
    }
    let empty = sections.is_empty().then(|| {
        let words = if only_changed && query.is_empty() {
            "You haven't changed a shortcut."
        } else {
            "No action matches. Try other words or keys."
        };
        div().px(px(4.)).text_size(px(13.)).line_height(px(19.)).text_color(t.text_muted).child(words)
    });
    let error_banner = keymap_error.map(|msg| {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(7.))
            .bg(with_alpha(t.red, 0x18))
            .border_1()
            .border_color(with_alpha(t.red, 0x55))
            .child(Icon::new(IconName::TriangleAlert).size(px(14.)).text_color(t.red))
            .child(div().flex_1().text_size(px(12.)).line_height(px(16.)).text_color(t.red).child(msg))
    });
    div()
        .flex()
        .flex_col()
        .gap(px(22.))
        .w_full()
        .child(tools(&search, only_changed, &t, cx))
        .children(error_banner)
        .children(sections)
        .children(empty)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn keystroke(control: bool, alt: bool, key: &str) -> Keystroke {
        Keystroke { modifiers: Modifiers { control, alt, ..Default::default() }, key: key.into(), key_char: None }
    }

    #[test]
    fn the_search_looks_up_shortcuts_but_keeps_its_editing_keys() {
        assert!(is_shortcut(&keystroke(true, false, "k")));
        assert!(is_shortcut(&keystroke(false, true, "1")));
        assert!(is_shortcut(&keystroke(false, false, "f12")));
        assert!(!is_shortcut(&keystroke(false, false, "f")), "typing an f");
        assert!(!is_shortcut(&keystroke(true, false, "v")), "pasting");
        assert!(!is_shortcut(&keystroke(true, false, "control")), "a modifier alone");
    }

    #[test]
    fn contexts_read_as_where_an_action_works() {
        assert_eq!(context_words("DoveFile > Input"), Some("In a file"));
        assert_eq!(context_words("Editor && vim_mode == normal"), Some("In a file"));
        assert_eq!(context_words("ProjectPanel && not_editing"), Some("In the file tree"));
        assert_eq!(context_words("AgentsPage"), Some("On a card"));
        assert_eq!(context_words("Unknown"), None);
    }

    #[test]
    fn every_preset_choice_is_a_preset_dove_knows() {
        for choice in PRESETS {
            let preset: keymap::Keymap = serde_json::from_value(choice.value.value()).expect(choice.label);
            assert_eq!(preset.label(), choice.label);
        }
    }

    fn shown_with<'a>(entry: &'a Entry, chips: [&str; 2]) -> Shown<'a> {
        Shown {
            entry,
            bindings: Vec::new(),
            chips: chips.iter().map(|chip| SharedString::from(chip.to_string())).collect(),
            context: None,
            detail: None,
            changed: false,
        }
    }

    #[test]
    fn the_search_finds_keys_in_a_row_or_every_word() {
        let task = Entry::new("Agents", "New task", None, actions::NewTask);
        let palette = Entry::new("Everywhere", "Search, run a command, or ask AI", None, actions::CommandPalette);
        let task = shown_with(&task, ["Ctrl", "N"]);
        let palette = shown_with(&palette, ["Ctrl", "K"]);
        assert!(matches(&task, "Ctrl N"));
        assert!(matches(&task, "agents new"));
        assert!(!matches(&task, "Ctrl K"));
        assert!(!matches(&palette, "Ctrl N"), "an n in its name and a Ctrl key aren't Ctrl N");
        assert!(matches(&palette, "ctrl k"));
    }

    #[test]
    fn keys_that_type_need_a_second_thought_as_a_shortcut_everywhere() {
        assert!(types_text(&keystroke(false, false, "e")));
        assert!(types_text(&keystroke(false, false, "enter")));
        assert!(types_text(&keystroke(false, false, "space")));
        let shift_e = Keystroke { modifiers: Modifiers { shift: true, ..Default::default() }, key: "e".into(), key_char: None };
        assert!(types_text(&shift_e), "Shift E types an E");
        assert!(!types_text(&keystroke(true, false, "e")));
        assert!(!types_text(&keystroke(false, true, "e")));
        assert!(!types_text(&keystroke(false, false, "f5")));
    }

    #[test]
    fn chord_recorder_accumulates_pops_confirms_unbinds_and_cancels() {
        let mut rec = ChordRecorder::default();

        // Bare modifier ignored.
        assert_eq!(rec.push(&keystroke(true, false, "control")), RecorderStep::Ignored);
        assert!(rec.is_empty());

        // Backspace on empty buffer unbinds.
        assert_eq!(rec.push(&keystroke(false, false, "backspace")), RecorderStep::Unbind);

        // Multi-keystroke chord: Ctrl+K Ctrl+S.
        let s1 = rec.push(&keystroke(true, false, "k"));
        assert!(matches!(s1, RecorderStep::Buffered { generation: 1 }));
        let s2 = rec.push(&keystroke(true, false, "s"));
        assert!(matches!(s2, RecorderStep::Buffered { generation: 2 }));
        assert_eq!(rec.format_keys(OperatingSystem::Windows), "ctrl-k ctrl-s");

        // Backspace pops last stroke instead of unbinding.
        let s3 = rec.push(&keystroke(false, false, "backspace"));
        assert!(matches!(s3, RecorderStep::Buffered { generation: 3 }));
        assert_eq!(rec.format_keys(OperatingSystem::Windows), "ctrl-k");

        // Accumulate up to MAX_CHORD_STROKES (4), then ignore 5th.
        rec.push(&keystroke(false, false, "f"));
        rec.push(&keystroke(false, false, "g"));
        rec.push(&keystroke(false, false, "h"));
        assert_eq!(rec.strokes.len(), MAX_CHORD_STROKES);
        assert_eq!(rec.push(&keystroke(false, false, "z")), RecorderStep::Ignored);

        // Enter confirms when non-empty.
        assert_eq!(rec.push(&keystroke(false, false, "enter")), RecorderStep::Confirm);

        // Esc cancels and clears buffer.
        assert_eq!(rec.push(&keystroke(false, false, "escape")), RecorderStep::Cancel);
        assert!(rec.is_empty());
    }

    #[test]
    fn context_validator_accepts_predicates_and_rejects_broken_ones() {
        assert!(validate_context_text(None).is_none());
        assert!(validate_context_text(Some("")).is_none());
        assert!(validate_context_text(Some("Editor && vim_mode == normal && !menu")).is_none());
        assert!(validate_context_text(Some("DoveFile > Input")).is_none());
        assert!(validate_context_text(Some("Editor &&")).is_some());
    }
}
