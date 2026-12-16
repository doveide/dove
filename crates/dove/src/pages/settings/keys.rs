//! Settings › Keyboard shortcuts (frame "Dove IDE · Settings · Keyboard
//! shortcuts", and "Recording a shortcut" / "A shortcut already in use" of
//! "Settings page · interactions").
//!
//! Every action of the menus and the command list, grouped by where it
//! works, with the keys that run it now. Clicking one records new keys (Esc
//! cancels, Backspace removes the shortcut); keys another action has say so
//! and let you take them ("New file would then have no shortcut") or pick
//! others. "Start from" picks the preset under it all
//! (`first_run::keymap`), "Only changed" shows the actions you changed, and
//! the search finds actions by name or by pressing their keys.
//!
//! What is changed is kept in `keyboard.bindings` (action name → keys or
//! none) and bound live by `first_run::keymap::sync`.

use std::rc::Rc;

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

use super::kit;
use crate::{
    actions::{self, CommandGroup, secondary_name},
    first_run::keymap::{self, BINDINGS_ID, Overrides, PRESET_ID},
    settings::{
        registry::{Choice, Control, Def, Page, PageDef, Setting},
        store::{self, RowCx, Scope},
    },
    theme::{Tokens, active_theme, tokens, with_alpha},
};

pub const PAGE: PageDef = PageDef {
    id: Page::Keys,
    title: "Keyboard shortcuts",
    subtitle: "Click a shortcut to change it. Every action in menus is listed here.",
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
    Choice::new(Def::Str("Vim"), "Vim").desc("Ctrl+W then v / s / q / o to split, close and zoom in files."),
];

fn never(_: &App) -> bool {
    false
}

pub const SETTINGS: &[Setting] = &[
    // The whole page draws in place of this section's title.
    Setting::new(PRESET_ID, Page::Keys, "", "Start from", Def::Str("Dove"), Control::Header(render))
        .legacy("/keymap")
        .words("keyboard shortcuts keys keybindings hotkeys bindings preset vs code jetbrains vim record")
        .on_change(keymap::sync),
    // Drawn by the page above; here for the store.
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

    /// An action whose row says where it works from its keys' context.
    fn keyed(group: &'static str, label: &str, action: impl Action) -> Self {
        Self { group, label: label.to_string().into(), detail: Detail::FromKeys, action: Box::new(action) }
    }

    fn name(&self) -> &'static str {
        self.action.name()
    }
}

/// The groups, in the page's order.
const GROUPS: [&str; 7] = ["Everywhere", "Editor", "Agents", "Run and debug", "Git", "Panes", "Binary"];

fn group_of(group: CommandGroup) -> &'static str {
    match group {
        CommandGroup::View => "Everywhere",
        CommandGroup::File => "Editor",
        CommandGroup::Agents => "Agents",
        CommandGroup::Build => "Run and debug",
        CommandGroup::Git => "Git",
        CommandGroup::Blocks => "Panes",
        CommandGroup::Binary => "Binary",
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
        "DoveFile" => "In a file",
        "DoveCommit" => "In the commit message",
        "DoveImage" => "On an image",
        "DoveFlowCanvas" => "On the flow canvas",
        "Terminal" => "In a terminal",
        "DoveEmptyEditor" => "With no file open",
        "DoveChanges" => "In a diff",
        "AgentsPage" => "On a card",
        "DoveBinary" | "BinaryDocument" => "In Binary",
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
        // State 24's keys, as the design words them.
        Entry::keyed("Binary", "Rename", crate::binary::Rename),
        Entry::keyed("Binary", "Comment", crate::binary::Comment),
        Entry::keyed("Binary", "Set type", crate::binary::SetType),
        Entry::keyed("Binary", "References", crate::binary::FindReferences),
        Entry::keyed("Binary", "Go to address", crate::binary::GoToAddress),
        Entry::keyed("Binary", "Go to function", crate::binary::GoToFunction),
        Entry::keyed("Binary", "C or assembly", crate::binary::ToggleCodeAssembly),
        Entry::keyed("Binary", "Follow the call", crate::binary::FollowCall),
        Entry::keyed("Binary", "Step into", crate::binary::StepInto),
        Entry::keyed("Binary", "Step over", crate::binary::StepOver),
        Entry::keyed("Binary", "Bookmark", crate::binary::learn::ToggleBookmark),
        Entry::keyed("Binary", "All bookmarks", crate::binary::ShowBookmarks),
        Entry::keyed("Binary", "Copy address", crate::binary::CopyAddress),
    ];
    for command in actions::commands("", active_theme(cx), true, true) {
        let name = command.action.name();
        // Themes and pull requests carry data: they can't have a key. An
        // alias's keys are its twin's row.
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

/// An action's binding that runs it now, as the page shows it: one that
/// holds everywhere, else the last one bound.
fn current(action: &dyn Action, keymap: &gpui_kit::Keymap) -> Option<KeyBinding> {
    let everywhere = keymap.bindings_for_action(action).rfind(|binding| binding.predicate().is_none()).cloned();
    everywhere.or_else(|| keymap.bindings_for_action(action).next_back().cloned())
}

/// An entry with its keys as bound now.
struct Shown<'a> {
    entry: &'a Entry,
    /// GPUI syntax ("ctrl-n"), for comparing.
    keys: Option<String>,
    /// As chips ("Ctrl", "N").
    chips: Vec<SharedString>,
    context: Option<String>,
    /// Where it works, in words.
    detail: Option<SharedString>,
    changed: bool,
}

fn shown<'a>(entries: &'a [Entry], overrides: &Overrides, cx: &App) -> Vec<Shown<'a>> {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    entries
        .iter()
        .map(|entry| {
            let binding = current(&*entry.action, &keymap);
            let chips = match &binding {
                Some(binding) => binding.keystrokes().iter().flat_map(|keystroke| Kbd::parts(keystroke.inner())).collect(),
                // A Ctrl K chord (Format selection) has no binding.
                None => crate::palette::keys_for(&*entry.action, cx)
                    .map(|keys| keys.split(' ').map(|part| SharedString::from(part.to_string())).collect())
                    .unwrap_or_default(),
            };
            let context = binding.as_ref().and_then(|binding| binding.predicate()).map(|predicate| predicate.to_string());
            let detail = match &entry.detail {
                Detail::Fixed(detail) => detail.clone(),
                Detail::FromKeys => context.as_deref().and_then(context_words).map(SharedString::from),
            };
            Shown {
                entry,
                keys: binding.as_ref().map(|binding| keymap::keys_of(binding, cx)),
                chips,
                context,
                detail,
                changed: overrides.contains_key(entry.name()),
            }
        })
        .collect()
}

/// The other entry with `keys` where `context` holds too, if any.
fn holder<'a>(shown: &'a [Shown<'a>], name: &str, keys: &str, context: Option<&str>) -> Option<&'a Shown<'a>> {
    shown.iter().find(|other| {
        other.entry.name() != name && other.keys.as_deref() == Some(keys) && keymap::contexts_overlap(context, other.context.as_deref())
    })
}

/// Whether `shown` matches `query`: keys in a row of its shortcut ("ctrl
/// n"), or every word in its name, where it works or its group.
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
    let text = format!("{} {} {}", shown.entry.label, shown.detail.as_deref().unwrap_or_default(), shown.entry.group).to_lowercase();
    words.iter().all(|word| text.contains(word))
}

/// Keys pressed while recording that another action has, or that type
/// text while the action works everywhere.
#[derive(Clone)]
struct Pending {
    keystroke: Keystroke,
    keys: String,
    /// The action that has them, with its name; `None`: they type text.
    other: Option<(&'static str, SharedString)>,
}

/// The page's own state.
#[derive(Default)]
struct KeysUi {
    only_changed: bool,
    /// The action whose keys are being recorded.
    recording: Option<&'static str>,
    pending: Option<Pending>,
    search: Option<Entity<InputState>>,
    rec_focus: Option<FocusHandle>,
    entries: Option<Rc<Vec<Entry>>>,
    _intercept: Option<Subscription>,
    _search_events: Option<Subscription>,
}

impl Global for KeysUi {}

/// Write `overrides` (none left: the setting goes back to its default).
fn save(overrides: Overrides, cx: &mut App) {
    let value = (!overrides.is_empty()).then(|| serde_json::to_value(&overrides).ok()).flatten();
    store::set(BINDINGS_ID, &Scope::User, value, cx);
}

/// Give `name` `keys` (`None`: no shortcut). Keys that are its own again
/// drop the change.
fn set_keys(name: &'static str, keys: Option<String>, cx: &mut App) {
    let mut overrides = keymap::overrides();
    let own: Vec<String> = {
        let keymap_rc = cx.key_bindings();
        let keymap_ref = keymap_rc.borrow();
        keymap::own_bindings(name, &keymap_ref).iter().map(|binding| keymap::keys_of(binding, cx)).collect()
    };
    match &keys {
        Some(keys) if own.len() == 1 && own[0] == *keys => {
            overrides.remove(name);
        }
        _ => {
            overrides.insert(name.to_string(), keys);
        }
    }
    save(overrides, cx);
}

fn reset(name: &'static str, cx: &mut App) {
    let mut overrides = keymap::overrides();
    if overrides.remove(name).is_some() {
        save(overrides, cx);
    }
}

fn stop_recording(cx: &mut App) {
    let ui = cx.default_global::<KeysUi>();
    ui.recording = None;
    ui.pending = None;
    cx.refresh_windows();
}

fn start_recording(name: &'static str, window: &mut Window, cx: &mut App) {
    let ui = cx.default_global::<KeysUi>();
    ui.recording = Some(name);
    ui.pending = None;
    if let Some(focus) = ui.rec_focus.clone() {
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
        Some(name) => start_recording(name, window, cx),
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

const MODIFIER_KEYS: [&str; 6] = ["control", "shift", "alt", "platform", "function", "fn"];

/// A key pressed while recording.
fn recorded(name: &'static str, keystroke: &Keystroke, cx: &mut App) {
    let plain = !keystroke.modifiers.modified();
    if plain && keystroke.key == "escape" {
        stop_recording(cx);
        return;
    }
    if plain && keystroke.key == "backspace" {
        stop_recording(cx);
        set_keys(name, None, cx);
        return;
    }
    let keys = keystroke.unparse(cx.platform_info().os);
    let Some(entries) = cx.default_global::<KeysUi>().entries.clone() else { return };
    let overrides = keymap::overrides();
    let context = own_context(name, cx);
    let conflict = {
        let shown = shown(&entries, &overrides, cx);
        holder(&shown, name, &keys, context.as_deref()).map(|other| (other.entry.name(), other.entry.label.clone()))
    };
    match conflict {
        Some(other) => {
            cx.default_global::<KeysUi>().pending = Some(Pending { keystroke: keystroke.clone(), keys, other: Some(other) });
            cx.refresh_windows();
        }
        // Bound everywhere, a key that types would stop typing it.
        None if context.is_none() && types_text(keystroke) => {
            cx.default_global::<KeysUi>().pending = Some(Pending { keystroke: keystroke.clone(), keys, other: None });
            cx.refresh_windows();
        }
        None => {
            stop_recording(cx);
            set_keys(name, Some(keys), cx);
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

/// Keys pressed anywhere: while recording they are the new shortcut (no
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
    let (fill, line, ink) =
        if conflict { (with_alpha(t.yellow, 0x24), with_alpha(t.yellow, 0x80), t.yellow) } else { (t.veil(0x14), t.veil(0x1a), t.text) };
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

fn chips(chips: &[SharedString], conflict: bool, t: &Tokens) -> Div {
    div().flex().flex_none().items_center().gap(px(4.)).children(chips.iter().map(|text| chip(text.clone(), conflict, t)))
}

/// The box keys are pressed into: the red dot and "Press keys" with the
/// modifiers held, or the keys pressed that are taken.
fn record_box(pending: Option<&Pending>, window: &Window, cx: &App) -> Div {
    let t = tokens(cx);
    let focus = cx.try_global::<KeysUi>().and_then(|ui| ui.rec_focus.clone());
    let base = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .py(px(3.))
        .min_h(px(26.))
        .rounded(px(6.))
        .bg(t.input_bg)
        .border(px(1.5))
        .border_color(t.blue)
        .when_some(focus, |this, focus| this.track_focus(&focus))
        .on_modifiers_changed(|_, _, cx| cx.refresh_windows());
    match pending {
        Some(pending) => base.child(chips(&Kbd::parts(&pending.keystroke), true, &t)),
        None => {
            let held = window.modifiers();
            let names: Vec<&str> = [
                (held.control, "Ctrl"),
                (held.alt, "Alt"),
                (held.shift, "Shift"),
                (held.platform, if cfg!(target_os = "macos") { "Cmd" } else { "Win" }),
            ]
            .into_iter()
            .filter_map(|(on, name)| on.then_some(name))
            .collect();
            base.child(div().size(px(7.)).rounded_full().bg(t.red))
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child("Press keys"))
                .children(names.into_iter().map(|name| {
                    div()
                        .flex_none()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(t.veil(0x1a))
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .line_height(px(15.))
                        .text_color(t.text)
                        .child(name)
                }))
        }
    }
}

/// One action's row.
fn entry_row(
    shown: &Shown,
    all: &[Shown],
    recording: Option<&'static str>,
    pending: Option<&Pending>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let name = shown.entry.name();
    let label: SharedString = shown.entry.label.clone();
    if recording == Some(name) {
        let under: AnyElement = match pending {
            Some(pending) => {
                let keys_words: String = Kbd::parts(&pending.keystroke).join(" ");
                let use_label = format!("Use it for {label}");
                let take = pending.clone();
                let (warning, after, take_label) = match &pending.other {
                    Some((_, other_label)) => (
                        format!("{keys_words} is already {other_label}."),
                        format!("{other_label} would then have no shortcut."),
                        use_label,
                    ),
                    None => (
                        format!("{keys_words} alone would run {label} everywhere, even while you type."),
                        format!("Add Ctrl, Alt or {}, or pick a function key.", if cfg!(target_os = "macos") { "Cmd" } else { "Win" }),
                        "Use it anyway".to_owned(),
                    ),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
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
                                let mut overrides = keymap::overrides();
                                overrides.insert(name.to_string(), Some(take.keys.clone()));
                                if let Some((other, _)) = take.other.clone() {
                                    overrides.insert(other.to_string(), None);
                                }
                                stop_recording(cx);
                                save(overrides, cx);
                            }))
                            .child(kit::outline_button("keys-pick-another", "Pick another", &t, |window, cx| {
                                cx.default_global::<KeysUi>().pending = None;
                                if let Some(focus) = cx.default_global::<KeysUi>().rec_focus.clone() {
                                    focus.focus(window, cx);
                                }
                                cx.refresh_windows();
                            })),
                    )
                    .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(after))
                    .into_any_element()
            }
            None => div()
                .text_size(px(12.))
                .line_height(px(15.))
                .text_color(t.text_muted)
                .child("Esc cancels · Backspace removes the shortcut")
                .into_any_element(),
        };
        return div()
            .id(ElementId::Name(format!("keys-rec-{name}").into()))
            .bg(with_alpha(t.blue, 0x0f))
            .on_mouse_down_out(|_, _, cx| stop_recording(cx))
            .child(kit::row(
                div().flex().flex_col().gap(px(3.)).child(kit::label(label, &t)).child(under),
                Some(record_box(pending, window, cx).into_any_element()),
            ))
            .into_any_element();
    }
    let conflict = shown
        .changed
        .then(|| shown.keys.as_deref().and_then(|keys| holder(all, name, keys, shown.context.as_deref())))
        .flatten()
        .map(|other| other.entry.label.clone());
    let group: SharedString = format!("keys-row-{name}").into();
    let label_line = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .when(shown.changed, |this| this.child(kit::changed_dot(&t)))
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
        .when(shown.changed, |this| {
            this.child(
                kit::link(ElementId::Name(format!("keys-reset-{name}").into()), "Reset", 11.5, &t, move |_, cx| reset(name, cx))
                    .invisible()
                    .group_hover(group.clone(), |this| this.visible()),
            )
        });
    let detail = shown.detail.clone();
    let keys: AnyElement = if shown.chips.is_empty() {
        div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_faint).child("No shortcut").into_any_element()
    } else {
        chips(&shown.chips, conflict.is_some(), &t).into_any_element()
    };
    div()
        .id(ElementId::Name(format!("keys-{name}").into()))
        .group(group)
        .cursor_pointer()
        .hover(|this| this.bg(t.veil(0x05)))
        .on_click(move |_, window, cx| start_recording(name, window, cx))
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

/// The search, "Start from" and "Only changed".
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
                .max_w(px(300.))
                .items_center()
                .gap(px(7.))
                .h(px(30.))
                .px(px(10.))
                .rounded(px(7.))
                .bg(t.veil(0x0f))
                .border_1()
                .border_color(t.veil(0x14))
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
}

/// Make the page's state the first time it shows: the search field, the
/// recording focus, the list and the key interceptor.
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
    let focus = cx.focus_handle();
    let intercept = cx.intercept_keystrokes(intercept);
    let entries = Rc::new(catalogue(cx));
    let ui = cx.default_global::<KeysUi>();
    ui.search = Some(search);
    ui.rec_focus = Some(focus);
    ui.entries = Some(entries);
    ui._intercept = Some(intercept);
    ui._search_events = Some(events);
}

/// The page under its header: the tools, then each group's actions.
fn render(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    if row.in_search {
        // Found by the search: the preset as a row (the kit gives it the
        // row's padding), with its list.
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
                    .child(kit::description("The shortcuts every action starts with. Yours stay on top.", &t)),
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
    let pending = ui.pending.clone();
    let query = search.read(cx).value().trim().to_string();
    let overrides = keymap::overrides();
    let all = shown(&entries, &overrides, cx);
    let mut sections: Vec<AnyElement> = Vec::new();
    for group in GROUPS {
        let rows: Vec<AnyElement> = all
            .iter()
            .filter(|shown| shown.entry.group == group)
            .filter(|shown| !only_changed || shown.changed || recording == Some(shown.entry.name()))
            .filter(|shown| query.is_empty() || matches(shown, &query) || recording == Some(shown.entry.name()))
            .map(|shown| entry_row(shown, &all, recording, pending.as_ref(), window, cx))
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
    div()
        .flex()
        .flex_col()
        .gap(px(22.))
        .w_full()
        .child(tools(&search, only_changed, &t, cx))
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
            keys: None,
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
}
