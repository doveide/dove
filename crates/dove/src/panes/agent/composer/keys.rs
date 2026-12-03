//! What the composer's keys do, decided apart from the view so every case
//! is testable: Enter sends (or queues while a turn runs), Ctrl+Enter
//! steers the running turn, Enter on an empty composer takes the docked
//! approval's first allow and Esc its deny, and while dictating Enter
//! finishes and Esc cancels. Hold Ctrl+Space to talk; Ctrl+Shift+K
//! (Cmd+Shift+K on macOS) compacts. A steer box has no queue: Enter, like
//! Ctrl+Enter, steers a running turn.

use dove_agents::{ApprovalKind, ApprovalOption};
use gpui_kit::Keystroke;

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
}
