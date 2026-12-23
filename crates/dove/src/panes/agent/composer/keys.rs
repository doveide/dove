//! What the composer's keys do, decided apart from the view so every case
//! is testable: Enter sends (the session queues it while a turn runs),
//! Ctrl+Enter steers the running turn, and while dictating Enter finishes
//! and Esc cancels. Hold Ctrl+Space to talk; Ctrl+Shift+K (Cmd+Shift+K on
//! macOS) compacts. A steer box has no queue: Enter, like Ctrl+Enter,
//! steers a running turn. In a task's box Esc closes the popover of the
//! box that shows, and only with none showing asks to stop the running
//! task.
//!
//! The send button's tooltip names the key the keymap binds to the
//! prompt's Enter now ([`send_key`]), not the one dove ships with.

use gpui_kit::component::input::Enter;
use gpui_kit::{Action, AsKeystroke as _, KeyContext, Keymap, Keystroke};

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
    /// Dictation is listening or transcribing.
    #[cfg(feature = "voice")]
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
    /// Stop listening and transcribe what was said.
    #[cfg(feature = "voice")]
    FinishVoice,
    /// Stop listening and drop it.
    #[cfg(feature = "voice")]
    CancelVoice,
}

pub(super) fn key_action(key: Key, state: KeyState) -> KeyAction {
    #[cfg(feature = "voice")]
    if state.dictating {
        return match key {
            Key::Escape => KeyAction::CancelVoice,
            Key::Enter | Key::CtrlEnter => KeyAction::FinishVoice,
        };
    }
    match key {
        Key::Escape => KeyAction::Ignore,
        _ if state.has_content => KeyAction::Submit { steer: state.busy && (key == Key::CtrlEnter || state.sends_now) },
        _ => KeyAction::Ignore,
    }
}

/// What Esc does in a task's box when dictation didn't take it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskEscape {
    /// Close the popover of the box that is open (what Ask and Always
    /// allow do): Esc means that popover, never the task.
    ClosePopover,
    /// Ask to stop the running task.
    Stop,
    /// Not the box's key here; let it through.
    Ignore,
}

/// Esc in a task's box in `state`, with one of its popovers `open`: the
/// popover closes first; with nothing open and a turn running, Esc asks to
/// stop the task, draft or not (the draft stays in the box).
pub(super) fn task_escape(state: KeyState, open: bool) -> TaskEscape {
    #[cfg(feature = "voice")]
    if state.dictating {
        return TaskEscape::Ignore;
    }
    if open {
        TaskEscape::ClosePopover
    } else if state.busy {
        TaskEscape::Stop
    } else {
        TaskEscape::Ignore
    }
}

/// Layered Escape precedence for the composer (#494):
///
/// 1. Slash command popup
/// 2. Open composer popover (e.g. permission card)
/// 3. Active Vim modal layer (Insert -> Normal, Visual -> Normal, pending count/op)
/// 4. Active voice dictation
/// 5. Busy task turn (asks to stop while keeping any draft)
/// 6. Fall through (`Ignore`)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ComposerEscapeState {
    pub slash_open: bool,
    pub popover_open: bool,
    pub vim_will_consume: bool,
    #[cfg(feature = "voice")]
    pub dictating: bool,
    pub busy: bool,
    pub is_task_box: bool,
}

/// Ordered action taken when plain Escape arrives in the composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComposerEscape {
    CloseSlashPopup,
    ClosePopover,
    VimConsume,
    #[cfg(feature = "voice")]
    CancelVoice,
    StopTask,
    Ignore,
}

/// Resolve plain Escape according to the composer's layered fallthrough order.
pub(super) fn composer_escape(state: ComposerEscapeState) -> ComposerEscape {
    if state.slash_open {
        return ComposerEscape::CloseSlashPopup;
    }
    if state.popover_open {
        return ComposerEscape::ClosePopover;
    }
    if state.vim_will_consume {
        return ComposerEscape::VimConsume;
    }
    #[cfg(feature = "voice")]
    if state.dictating {
        return ComposerEscape::CancelVoice;
    }
    if state.busy && state.is_task_box {
        return ComposerEscape::StopTask;
    }
    ComposerEscape::Ignore
}

/// The buttons at the right end of a task's box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TaskButtons {
    /// Stop the running task.
    pub stop: bool,
    /// Send what is typed (or dictated).
    pub send: bool,
}

/// While the task works Stop always shows; Send joins it once there is
/// something to send. Idle, there is only Send.
pub(super) fn task_buttons(busy: bool, can_send: bool) -> TaskButtons {
    TaskButtons { stop: busy, send: can_send || !busy }
}

/// Ctrl+Space, held to talk.
#[cfg(feature = "voice")]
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
    let typed = KeyState {
        has_content: true,
        #[cfg(feature = "voice")]
        dictating: false,
        ..state
    };
    match key_action(Key::Enter, typed) {
        KeyAction::Submit { steer: true } => SendKind::Steer,
        _ if state.busy => SendKind::Queue,
        _ => SendKind::Send,
    }
}

/// The key that sends from a field whose key contexts (outermost first)
/// are `contexts`, as `keymap` binds it; `None` when no key reaches it.
pub(super) fn send_key(keymap: &Keymap, contexts: &[KeyContext]) -> Option<Keystroke> {
    bound_key(keymap, contexts, &Enter { secondary: false, shift: false })
}

/// The first keystroke of the key that runs `action` in `contexts`: its
/// binding added last whose keys no other binding takes there (GPUI's rule
/// for what a key runs, so a preset's or a user's binding over dove's is
/// the one named).
fn bound_key(keymap: &Keymap, contexts: &[KeyContext], action: &dyn Action) -> Option<Keystroke> {
    let binding = keymap.bindings_for_action(action).rev().find(|binding| {
        let (winners, _) = keymap.bindings_for_input(binding.keystrokes(), contexts);
        winners.first().is_some_and(|winner| winner.action().partial_eq(action))
    })?;
    Some(binding.keystrokes().first()?.as_keystroke().clone())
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
    fn escape_is_left_alone_without_dictation() {
        assert_eq!(key_action(Key::Escape, idle()), KeyAction::Ignore);
        assert_eq!(key_action(Key::Escape, busy()), KeyAction::Ignore);
    }

    #[test]
    fn escape_closes_an_open_popover_and_never_stops_the_task_then() {
        let working = KeyState { busy: true, ..KeyState::default() };
        assert_eq!(task_escape(working, true), TaskEscape::ClosePopover);
        // The popover closed, the next Esc stops.
        assert_eq!(task_escape(working, false), TaskEscape::Stop);
        // Idle there is nothing to stop.
        assert_eq!(task_escape(KeyState::default(), false), TaskEscape::Ignore);
        // A draft never keeps Esc from asking to stop (#346).
        assert_eq!(task_escape(KeyState { has_content: true, ..working }, false), TaskEscape::Stop);
        assert_eq!(task_escape(KeyState { has_content: true, ..working }, true), TaskEscape::ClosePopover);
        #[cfg(feature = "voice")]
        assert_eq!(task_escape(KeyState { dictating: true, ..working }, true), TaskEscape::Ignore);
    }

    #[test]
    fn stop_stays_beside_send_while_the_task_works() {
        assert_eq!(task_buttons(true, false), TaskButtons { stop: true, send: false });
        assert_eq!(task_buttons(true, true), TaskButtons { stop: true, send: true });
        assert_eq!(task_buttons(false, true), TaskButtons { stop: false, send: true });
        assert_eq!(task_buttons(false, false), TaskButtons { stop: false, send: true });
    }

    #[cfg(feature = "voice")]
    #[test]
    fn dictation_owns_enter_and_escape() {
        for state in [idle(), busy(), KeyState::default()] {
            let state = KeyState { dictating: true, ..state };
            assert_eq!(key_action(Key::Escape, state), KeyAction::CancelVoice);
            assert_eq!(key_action(Key::Enter, state), KeyAction::FinishVoice);
            assert_eq!(key_action(Key::CtrlEnter, state), KeyAction::FinishVoice);
        }
    }

    #[cfg(feature = "voice")]
    #[test]
    fn recognises_push_to_talk() {
        let key = |text: &'static str| Keystroke::parse(text).expect("a valid keystroke");
        assert!(is_push_to_talk(&key("ctrl-space")));
        assert!(!is_push_to_talk(&key("space")));
        assert!(!is_push_to_talk(&key("ctrl-shift-space")));
    }

    #[test]
    fn recognises_compact_shortcut() {
        let key = |text: &'static str| Keystroke::parse(text).expect("a valid keystroke");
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
        #[cfg(feature = "voice")]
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

    fn key(text: &'static str) -> Option<Keystroke> {
        Some(Keystroke::parse(text).expect("a valid keystroke"))
    }

    const STEER: Enter = Enter { secondary: true, shift: false };

    #[test]
    fn finds_the_keys_the_keymap_binds() {
        let mut bindings = crate::actions::default_bindings();
        bindings.extend(input_bindings());
        let keymap = Keymap::new(bindings);
        assert_eq!(send_key(&keymap, &prompt()), key("enter"));
        assert_eq!(bound_key(&keymap, &prompt(), &STEER), key(crate::actions::secondary!("enter")));
        assert_eq!(bound_key(&keymap, &prompt(), &Enter { secondary: false, shift: true }), key("shift-enter"));
    }

    #[test]
    fn finds_a_key_bound_over_doves() {
        use gpui_kit::KeyBinding;
        // A later binding moves sending to Alt+Enter in the composer: that
        // is the key named there.
        let mut bindings = input_bindings();
        bindings.push(KeyBinding::new("alt-enter", Enter { secondary: false, shift: false }, Some("DoveComposer > Input")));
        let keymap = Keymap::new(bindings);
        assert_eq!(send_key(&keymap, &prompt()), key("alt-enter"));
        // In a field outside the composer that binding does not apply.
        let elsewhere = [KeyContext::parse("Input").expect("a key context")];
        assert_eq!(send_key(&keymap, &elsewhere), key("enter"));
    }

    #[test]
    fn a_key_taken_by_another_binding_is_not_named() {
        use gpui_kit::{KeyBinding, NoAction};
        // Something else takes the steer's key in the composer: no key
        // steers.
        let mut bindings = input_bindings();
        bindings.push(KeyBinding::new(crate::actions::secondary!("enter"), crate::actions::CommitStaged, Some("DoveComposer > Input")));
        let keymap = Keymap::new(bindings);
        assert_eq!(bound_key(&keymap, &prompt(), &STEER), None);
        assert_eq!(send_key(&keymap, &prompt()), key("enter"));
        // Unbound altogether (a keymap's `null`): the same.
        let mut bindings = input_bindings();
        bindings.push(KeyBinding::new(crate::actions::secondary!("enter"), NoAction, Some("Input")));
        assert_eq!(bound_key(&Keymap::new(bindings), &prompt(), &STEER), None);
        // No keymap at all binds nothing.
        assert_eq!(send_key(&Keymap::default(), &prompt()), None);
    }

    #[test]
    fn layered_escape_precedence_with_vim_popovers_dictation_and_busy_turn() {
        // 1. Slash popup beats everything.
        assert_eq!(
            composer_escape(ComposerEscapeState {
                slash_open: true,
                popover_open: true,
                vim_will_consume: true,
                #[cfg(feature = "voice")]
                dictating: true,
                busy: true,
                is_task_box: true,
            }),
            ComposerEscape::CloseSlashPopup
        );

        // 2. Popover beats Vim, dictation, and busy turn.
        assert_eq!(
            composer_escape(ComposerEscapeState {
                popover_open: true,
                vim_will_consume: true,
                #[cfg(feature = "voice")]
                dictating: true,
                busy: true,
                is_task_box: true,
                ..ComposerEscapeState::default()
            }),
            ComposerEscape::ClosePopover
        );

        // 3. Vim Insert/Visual/pending consumes Escape before dictation or stopping a busy turn.
        assert_eq!(
            composer_escape(ComposerEscapeState {
                vim_will_consume: true,
                #[cfg(feature = "voice")]
                dictating: true,
                busy: true,
                is_task_box: true,
                ..ComposerEscapeState::default()
            }),
            ComposerEscape::VimConsume
        );

        // 4. Once Vim is idle in Normal mode (`vim_will_consume == false`), Escape falls through
        //    to voice dictation first, then busy task stop, then Ignore!
        #[cfg(feature = "voice")]
        assert_eq!(
            composer_escape(ComposerEscapeState { dictating: true, busy: true, is_task_box: true, ..ComposerEscapeState::default() }),
            ComposerEscape::CancelVoice
        );

        assert_eq!(
            composer_escape(ComposerEscapeState { busy: true, is_task_box: true, ..ComposerEscapeState::default() }),
            ComposerEscape::StopTask
        );

        assert_eq!(composer_escape(ComposerEscapeState::default()), ComposerEscape::Ignore);
    }
}
