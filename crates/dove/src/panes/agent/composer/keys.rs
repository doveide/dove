//! What the composer's keys do, decided apart from the view so every case
//! is testable: Enter sends (or queues while a turn runs), Ctrl+Enter
//! steers the running turn, Enter on an empty composer takes the docked
//! approval's first allow and Esc its deny, and while dictating Enter
//! finishes and Esc cancels. Hold Ctrl+Space to talk; Ctrl+Shift+K
//! (Cmd+Shift+K on macOS) compacts. A steer box has no queue: Enter, like
//! Ctrl+Enter, steers a running turn.
//!
//! What the composer says about those keys ([`SendKeys`], [`busy_hint`],
//! [`idle_hint`]) names the keys the keymap binds to the prompt's Enter
//! now, not the ones dove ships with.

use dove_agents::{ApprovalKind, ApprovalOption};
use gpui_kit::component::{input::Enter, kbd::Kbd};
use gpui_kit::{Action, AsKeystroke as _, KeyContext, Keymap, Keystroke, SharedString};

/// A key the composer acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Enter,
    /// Ctrl+Enter (Cmd+Enter on macOS).
    CtrlEnter,
    Escape,
}

/// What the composer is showing when a key arrives.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct KeyState {
    /// A turn is running: a send queues, Ctrl+Enter steers.
    pub busy: bool,
    /// There is text or an attachment to send.
    pub has_content: bool,
    /// The docked approval has an option Enter takes.
    pub can_allow: bool,
    /// The docked approval has an option Esc takes.
    pub can_deny: bool,
    /// Dictation is listening or transcribing.
    pub dictating: bool,
    /// A steer box: every send goes now, a steer while a turn runs.
    pub sends_now: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyAction {
    /// Not the composer's key here; let it through.
    Ignore,
    /// Send what's in the composer. `steer` delivers it into the running
    /// turn; otherwise it starts a turn, or queues behind the running one.
    Submit { steer: bool },
    /// Take the approval's first allowing option.
    Allow,
    /// Take the approval's denying option.
    Deny,
    /// Stop listening and transcribe what was said.
    FinishVoice,
    /// Stop listening and drop it.
    CancelVoice,
}

pub(super) fn key_action(key: Key, state: KeyState) -> KeyAction {
    if state.dictating {
        return match key {
            Key::Escape => KeyAction::CancelVoice,
            Key::Enter | Key::CtrlEnter => KeyAction::FinishVoice,
        };
    }
    match key {
        Key::Escape if state.can_deny => KeyAction::Deny,
        Key::Escape => KeyAction::Ignore,
        _ if state.has_content => KeyAction::Submit {
            steer: state.busy && (key == Key::CtrlEnter || state.sends_now),
        },
        Key::Enter if state.can_allow => KeyAction::Allow,
        _ => KeyAction::Ignore,
    }
}

/// The option Enter takes: the first allow-once, else the first
/// allow-always, else (a question with free choices) the first choice.
pub(super) fn allow_option(options: &[ApprovalOption]) -> Option<usize> {
    [ApprovalKind::AllowOnce, ApprovalKind::AllowAlways, ApprovalKind::Choice]
        .into_iter()
        .find_map(|kind| options.iter().position(|option| option.kind == kind))
}

/// The option Esc takes: the first reject-once, else reject-always.
pub(super) fn deny_option(options: &[ApprovalOption]) -> Option<usize> {
    [ApprovalKind::RejectOnce, ApprovalKind::RejectAlways]
        .into_iter()
        .find_map(|kind| options.iter().position(|option| option.kind == kind))
}

/// Ctrl+Space, held to talk.
pub(super) fn is_push_to_talk(keystroke: &Keystroke) -> bool {
    let m = &keystroke.modifiers;
    keystroke.key == "space" && m.control && !m.shift && !m.alt && !m.platform
}

/// Ctrl+Shift+K (Cmd+Shift+K on macOS), compact now.
pub(super) fn is_compact(keystroke: &Keystroke) -> bool {
    let compact = Keystroke::parse(crate::actions::secondary!("shift-k")).expect("a valid keystroke");
    keystroke.key.eq_ignore_ascii_case("k") && keystroke.modifiers == compact.modifiers
}

/// What a send from the composer does now, which its send button shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SendKind {
    /// It starts a turn.
    Send,
    /// It waits for the running turn (or the compaction) to end.
    Queue,
    /// It goes into the running turn.
    Steer,
}

/// What Enter does with a message typed in `state`.
pub(super) fn send_kind(state: KeyState) -> SendKind {
    let typed = KeyState { has_content: true, dictating: false, ..state };
    match key_action(Key::Enter, typed) {
        KeyAction::Submit { steer: true } => SendKind::Steer,
        _ if state.busy => SendKind::Queue,
        _ => SendKind::Send,
    }
}

/// A key as the keymap binds it: how hints name it ("Ctrl+Enter", "⌘⏎"
/// on macOS) and its first keystroke, for a tooltip's keycaps.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct BoundKey {
    pub label: SharedString,
    pub keystroke: Keystroke,
}

/// The prompt's keys as the keymap binds them now; `None` for one that no
/// key reaches.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SendKeys {
    /// Sends; queues while a turn runs.
    pub send: Option<BoundKey>,
    /// Steers the running turn.
    pub steer: Option<BoundKey>,
    /// Starts a new line.
    pub newline: Option<BoundKey>,
}

/// The keys of the prompt's Enter, read from `keymap` for a field whose key
/// contexts (outermost first) are `contexts`.
pub(super) fn send_keys(keymap: &Keymap, contexts: &[KeyContext]) -> SendKeys {
    let key = |secondary, shift| bound_key(keymap, contexts, &Enter { secondary, shift });
    SendKeys { send: key(false, false), steer: key(true, false), newline: key(false, true) }
}

/// The key that runs `action` in `contexts`: its binding added last whose
/// keys no other binding takes there (GPUI's rule for what a key runs, so a
/// preset's or a user's binding over dove's is the one named).
fn bound_key(keymap: &Keymap, contexts: &[KeyContext], action: &dyn Action) -> Option<BoundKey> {
    let binding = keymap.bindings_for_action(action).rev().find(|binding| {
        let (winners, _) = keymap.bindings_for_input(binding.keystrokes(), contexts);
        winners.first().is_some_and(|winner| winner.action().partial_eq(action))
    })?;
    let keystrokes = binding.keystrokes();
    let label = keystrokes.iter().map(|keystroke| Kbd::format(keystroke.as_keystroke())).collect::<Vec<_>>().join(" ");
    Some(BoundKey { label: label.into(), keystroke: keystrokes.first()?.as_keystroke().clone() })
}

/// The bar's hint while a turn runs, a key and what it does at a time:
/// "Enter queues", "Ctrl+Enter steers". Without a key that steers, the
/// queued prompt's own button is what does.
pub(super) fn busy_hint(keys: &SendKeys) -> Vec<(SharedString, &'static str)> {
    let mut hint = Vec::with_capacity(2);
    if let Some(send) = &keys.send {
        hint.push((send.label.clone(), "queues"));
    }
    match &keys.steer {
        Some(steer) => hint.push((steer.label.clone(), "steers")),
        None => hint.push(("Send now".into(), "steers")),
    }
    hint
}

/// The bar's hint while the agent is idle: "Enter to send · Shift+Enter
/// for a new line".
pub(super) fn idle_hint(keys: &SendKeys) -> SharedString {
    let send = keys.send.as_ref().map(|key| format!("{} to send", key.label));
    let newline = keys.newline.as_ref().map(|key| format!("{} for a new line", key.label));
    send.into_iter().chain(newline).collect::<Vec<_>>().join(" · ").into()
}

/// The queue button's tooltip: what it does, and the key that steers
/// instead.
pub(super) fn queue_tooltip(keys: &SendKeys, compacting: bool) -> SharedString {
    let queue = if compacting { "Queue for when compaction ends" } else { "Queue for when this answer ends" };
    match &keys.steer {
        Some(steer) if !compacting => format!("{queue} · {} steers it in now", steer.label).into(),
        _ => queue.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn idle() -> KeyState {
        KeyState { has_content: true, ..KeyState::default() }
    }

    fn busy() -> KeyState {
        KeyState { busy: true, has_content: true, ..KeyState::default() }
    }

    #[test]
    fn enter_sends_when_idle_and_queues_when_busy() {
        assert_eq!(key_action(Key::Enter, idle()), KeyAction::Submit { steer: false });
        // Busy: a plain send; the session queues it behind the turn.
        assert_eq!(key_action(Key::Enter, busy()), KeyAction::Submit { steer: false });
    }

    #[test]
    fn ctrl_enter_steers_only_while_busy() {
        assert_eq!(key_action(Key::CtrlEnter, busy()), KeyAction::Submit { steer: true });
        assert_eq!(key_action(Key::CtrlEnter, idle()), KeyAction::Submit { steer: false });
    }

    #[test]
    fn a_steer_box_steers_with_enter_too() {
        let steer_box = |state: KeyState| KeyState { sends_now: true, ..state };
        assert_eq!(key_action(Key::Enter, steer_box(busy())), KeyAction::Submit { steer: true });
        assert_eq!(key_action(Key::CtrlEnter, steer_box(busy())), KeyAction::Submit { steer: true });
        // Idle there is nothing to steer: it starts a turn.
        assert_eq!(key_action(Key::Enter, steer_box(idle())), KeyAction::Submit { steer: false });
        assert_eq!(key_action(Key::Enter, steer_box(KeyState::default())), KeyAction::Ignore);
    }

    #[test]
    fn nothing_to_send_is_ignored() {
        let empty = KeyState::default();
        assert_eq!(key_action(Key::Enter, empty), KeyAction::Ignore);
        assert_eq!(key_action(Key::CtrlEnter, KeyState { busy: true, ..empty }), KeyAction::Ignore);
    }

    #[test]
    fn escape_is_left_alone_without_an_approval_or_dictation() {
        assert_eq!(key_action(Key::Escape, idle()), KeyAction::Ignore);
        assert_eq!(key_action(Key::Escape, busy()), KeyAction::Ignore);
    }

    #[test]
    fn approval_takes_enter_on_an_empty_composer_and_escape_always() {
        let docked = KeyState { busy: true, can_allow: true, can_deny: true, ..KeyState::default() };
        assert_eq!(key_action(Key::Enter, docked), KeyAction::Allow);
        assert_eq!(key_action(Key::Escape, docked), KeyAction::Deny);
        // Ctrl+Enter never approves.
        assert_eq!(key_action(Key::CtrlEnter, docked), KeyAction::Ignore);
        // With text typed, Enter sends it rather than approving.
        let typed = KeyState { has_content: true, ..docked };
        assert_eq!(key_action(Key::Enter, typed), KeyAction::Submit { steer: false });
        assert_eq!(key_action(Key::Escape, typed), KeyAction::Deny);
    }

    #[test]
    fn dictation_owns_enter_and_escape() {
        for state in [idle(), busy(), KeyState { dictating: true, can_deny: true, ..busy() }] {
            let state = KeyState { dictating: true, ..state };
            assert_eq!(key_action(Key::Escape, state), KeyAction::CancelVoice);
            assert_eq!(key_action(Key::Enter, state), KeyAction::FinishVoice);
            assert_eq!(key_action(Key::CtrlEnter, state), KeyAction::FinishVoice);
        }
    }

    fn option(id: &str, kind: ApprovalKind) -> ApprovalOption {
        ApprovalOption { id: id.into(), label: id.to_string(), kind }
    }

    #[test]
    fn picks_the_allow_and_deny_options() {
        let options = [
            option("deny", ApprovalKind::RejectOnce),
            option("always", ApprovalKind::AllowAlways),
            option("once", ApprovalKind::AllowOnce),
        ];
        assert_eq!(allow_option(&options), Some(2));
        assert_eq!(deny_option(&options), Some(0));
        let ask = [option("a", ApprovalKind::Choice), option("b", ApprovalKind::Choice)];
        assert_eq!(allow_option(&ask), Some(0));
        assert_eq!(deny_option(&ask), None);
        assert_eq!(deny_option(&[option("never", ApprovalKind::RejectAlways)]), Some(0));
    }

    #[test]
    fn recognises_the_shortcuts() {
        let key = |text: &'static str| Keystroke::parse(text).expect("a valid keystroke");
        assert!(is_push_to_talk(&key("ctrl-space")));
        assert!(!is_push_to_talk(&key("space")));
        assert!(!is_push_to_talk(&key("ctrl-shift-space")));
        assert!(is_compact(&key(crate::actions::secondary!("shift-k"))));
        assert!(!is_compact(&key(crate::actions::secondary!("k"))));
        assert!(!is_compact(&key("alt-shift-k")));
    }

    #[test]
    fn the_send_button_follows_what_enter_does() {
        assert_eq!(send_kind(idle()), SendKind::Send);
        assert_eq!(send_kind(busy()), SendKind::Queue);
        // Before anything is typed, and while dictating, it is the same.
        assert_eq!(send_kind(KeyState { busy: true, ..KeyState::default() }), SendKind::Queue);
        assert_eq!(send_kind(KeyState { dictating: true, ..busy() }), SendKind::Queue);
        // A steer box has no queue.
        assert_eq!(send_kind(KeyState { sends_now: true, ..busy() }), SendKind::Steer);
        assert_eq!(send_kind(KeyState { sends_now: true, ..idle() }), SendKind::Send);
    }

    /// The input's own Enter bindings, as gpui-component binds them.
    fn input_bindings() -> Vec<gpui_kit::KeyBinding> {
        use gpui_kit::KeyBinding;
        vec![
            KeyBinding::new("enter", Enter { secondary: false, shift: false }, Some("Input")),
            KeyBinding::new("shift-enter", Enter { secondary: false, shift: true }, Some("Input")),
            KeyBinding::new(crate::actions::secondary!("enter"), Enter { secondary: true, shift: false }, Some("Input")),
        ]
    }

    /// The prompt's key contexts in an agent block.
    fn prompt() -> Vec<KeyContext> {
        ["DoveAgent", "DoveComposer", "Input"].map(|context| KeyContext::parse(context).expect("a key context")).to_vec()
    }

    fn labels(keys: &SendKeys) -> [Option<&str>; 3] {
        [&keys.send, &keys.steer, &keys.newline].map(|key| key.as_ref().map(|key| key.label.as_ref()))
    }

    /// "Ctrl+Enter" here, "⌘⏎" on macOS.
    fn named(keys: &'static str) -> String {
        Kbd::format(&Keystroke::parse(keys).expect("a valid keystroke"))
    }

    #[test]
    fn names_the_keys_the_keymap_binds() {
        let mut bindings = crate::actions::default_bindings();
        bindings.extend(input_bindings());
        let keys = send_keys(&Keymap::new(bindings), &prompt());
        let (enter, steer, newline) = (named("enter"), named(crate::actions::secondary!("enter")), named("shift-enter"));
        assert_eq!(labels(&keys), [Some(&*enter), Some(&*steer), Some(&*newline)]);
        let pressed = Keystroke::parse(crate::actions::secondary!("enter")).ok();
        assert_eq!(keys.steer.as_ref().map(|key| &key.keystroke), pressed.as_ref());
        #[cfg(not(target_os = "macos"))]
        assert_eq!((&*enter, &*steer, &*newline), ("Enter", "Ctrl+Enter", "Shift+Enter"));
        #[cfg(target_os = "macos")]
        assert_eq!((&*enter, &*steer, &*newline), ("⏎", "⌘⏎", "⇧⏎"));
        let said: Vec<String> = busy_hint(&keys).iter().map(|(key, does)| format!("{key} {does}")).collect();
        assert_eq!(said, [format!("{enter} queues"), format!("{steer} steers")]);
        assert_eq!(idle_hint(&keys), format!("{enter} to send · {newline} for a new line"));
        assert_eq!(queue_tooltip(&keys, false), format!("Queue for when this answer ends · {steer} steers it in now"));
        assert_eq!(queue_tooltip(&keys, true), "Queue for when compaction ends");
    }

    #[test]
    fn names_a_key_bound_over_doves() {
        use gpui_kit::KeyBinding;
        // A later binding moves the steer to Alt+Enter in the composer:
        // that is the key named there.
        let mut bindings = input_bindings();
        bindings.push(KeyBinding::new("alt-enter", Enter { secondary: true, shift: false }, Some("DoveComposer > Input")));
        let keymap = Keymap::new(bindings);
        assert_eq!(labels(&send_keys(&keymap, &prompt()))[1], Some(&*named("alt-enter")));
        // In a field outside the composer that binding does not apply.
        let elsewhere = [KeyContext::parse("Input").expect("a key context")];
        assert_eq!(labels(&send_keys(&keymap, &elsewhere))[1], Some(&*named(crate::actions::secondary!("enter"))));
    }

    #[test]
    fn a_key_taken_by_another_binding_is_not_named() {
        use gpui_kit::{KeyBinding, NoAction};
        // Something else takes the steer's key in the composer: no key
        // steers, and the hint points at the queued prompt's button.
        let mut bindings = input_bindings();
        bindings.push(KeyBinding::new(crate::actions::secondary!("enter"), crate::actions::CommitStaged, Some("DoveComposer > Input")));
        let keys = send_keys(&Keymap::new(bindings), &prompt());
        assert_eq!(labels(&keys), [Some(&*named("enter")), None, Some(&*named("shift-enter"))]);
        let said: Vec<String> = busy_hint(&keys).iter().map(|(key, does)| format!("{key} {does}")).collect();
        assert_eq!(said, [format!("{} queues", named("enter")), "Send now steers".to_string()]);
        assert_eq!(queue_tooltip(&keys, false), "Queue for when this answer ends");
        // Unbound altogether (a keymap's `null`): the same.
        let mut bindings = input_bindings();
        bindings.push(KeyBinding::new(crate::actions::secondary!("enter"), NoAction, Some("Input")));
        let keys = send_keys(&Keymap::new(bindings), &prompt());
        assert_eq!(labels(&keys)[1], None);
        // No keymap at all names nothing.
        assert_eq!(send_keys(&Keymap::default(), &prompt()), SendKeys::default());
        assert_eq!(idle_hint(&SendKeys::default()), "");
    }
}
