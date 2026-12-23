//! Pure deterministic terminal lifecycle policy state machine for declarative
//! tasks (`reveal`, `hide`, `use_new_terminal`, `allow_concurrent_runs`).

use crate::model::{HidePolicy, RevealPolicy};

/// UI action to take when a task terminal is spawned (or reused).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpawnUiAction {
    /// Ensure the bottom terminal dock is visible and the task tab is selected.
    pub show_dock: bool,
    /// Move keyboard focus into the task terminal.
    pub focus_terminal: bool,
}

/// UI action to take when a task's command exits with `exit_code`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExitUiAction {
    /// Reveal the bottom terminal dock and select the task tab (e.g. `reveal: on_error`).
    pub show_dock: bool,
    /// Focus the task terminal after revealing it.
    pub focus_terminal: bool,
    /// Close/hide the task terminal tab automatically (`hide: on_success` / `always`).
    pub close_terminal: bool,
}

/// Current execution state of an existing terminal tab belonging to the same task label.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExistingTerminalState {
    /// The previous invocation of this task is still running.
    Running,
    /// The previous invocation has exited and the terminal tab is idle.
    Idle,
}

/// Decision for whether to reuse an existing task terminal, open a fresh one,
/// or refuse a concurrent launch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReuseOrNewAction {
    /// Open a brand-new terminal tab for this run.
    SpawnNew,
    /// Reuse the existing idle terminal tab for the same task label.
    ReuseExisting,
    /// Do not spawn because the same task is already running and `allow_concurrent_runs` is `false`.
    SkipAlreadyRunning,
}

/// Determine whether to show and/or focus the terminal dock when spawning a task.
pub fn evaluate_spawn_ui(reveal: RevealPolicy) -> SpawnUiAction {
    match reveal {
        RevealPolicy::Always => SpawnUiAction { show_dock: true, focus_terminal: true },
        RevealPolicy::NoFocus => SpawnUiAction { show_dock: true, focus_terminal: false },
        RevealPolicy::Never | RevealPolicy::OnError => SpawnUiAction { show_dock: false, focus_terminal: false },
    }
}

/// Determine whether to reveal/focus or close/hide the task terminal when the
/// task exits with `exit_code`.
pub fn evaluate_exit_ui(reveal: RevealPolicy, hide: HidePolicy, exit_code: i32) -> ExitUiAction {
    match hide {
        HidePolicy::Always => ExitUiAction { show_dock: false, focus_terminal: false, close_terminal: true },
        HidePolicy::OnSuccess if exit_code == 0 => ExitUiAction { show_dock: false, focus_terminal: false, close_terminal: true },
        HidePolicy::OnSuccess | HidePolicy::Never => {
            if exit_code != 0 && reveal == RevealPolicy::OnError {
                ExitUiAction { show_dock: true, focus_terminal: true, close_terminal: false }
            } else {
                ExitUiAction { show_dock: false, focus_terminal: false, close_terminal: false }
            }
        }
    }
}

/// Determine whether spawning a task should open a new terminal, reuse an
/// existing idle terminal tab, or skip because an instance is already running.
pub fn evaluate_terminal_reuse(
    use_new_terminal: bool,
    allow_concurrent_runs: bool,
    existing_state: Option<ExistingTerminalState>,
) -> ReuseOrNewAction {
    match existing_state {
        None => ReuseOrNewAction::SpawnNew,
        Some(ExistingTerminalState::Running) => {
            if allow_concurrent_runs {
                ReuseOrNewAction::SpawnNew
            } else {
                ReuseOrNewAction::SkipAlreadyRunning
            }
        }
        Some(ExistingTerminalState::Idle) => {
            if use_new_terminal {
                ReuseOrNewAction::SpawnNew
            } else {
                ReuseOrNewAction::ReuseExisting
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_ui_covers_all_reveal_policies() {
        assert_eq!(evaluate_spawn_ui(RevealPolicy::Always), SpawnUiAction { show_dock: true, focus_terminal: true });
        assert_eq!(evaluate_spawn_ui(RevealPolicy::NoFocus), SpawnUiAction { show_dock: true, focus_terminal: false });
        assert_eq!(evaluate_spawn_ui(RevealPolicy::Never), SpawnUiAction { show_dock: false, focus_terminal: false });
        assert_eq!(evaluate_spawn_ui(RevealPolicy::OnError), SpawnUiAction { show_dock: false, focus_terminal: false });
    }

    #[test]
    fn exit_ui_full_deterministic_matrix() {
        let reveals = [RevealPolicy::Always, RevealPolicy::Never, RevealPolicy::NoFocus, RevealPolicy::OnError];
        let hides = [HidePolicy::Never, HidePolicy::OnSuccess, HidePolicy::Always];

        for reveal in reveals {
            for hide in hides {
                for exit_code in [0, 1, -1, 130] {
                    let act = evaluate_exit_ui(reveal, hide, exit_code);
                    // Never contradictory: cannot both close and show/focus.
                    assert!(
                        !(act.close_terminal && (act.show_dock || act.focus_terminal)),
                        "contradictory action for {reveal:?}/{hide:?}/{exit_code}"
                    );
                    match hide {
                        HidePolicy::Always => {
                            assert_eq!(act, ExitUiAction { show_dock: false, focus_terminal: false, close_terminal: true });
                        }
                        HidePolicy::OnSuccess if exit_code == 0 => {
                            assert_eq!(act, ExitUiAction { show_dock: false, focus_terminal: false, close_terminal: true });
                        }
                        HidePolicy::OnSuccess | HidePolicy::Never => {
                            if exit_code != 0 && reveal == RevealPolicy::OnError {
                                assert_eq!(act, ExitUiAction { show_dock: true, focus_terminal: true, close_terminal: false });
                            } else {
                                assert_eq!(act, ExitUiAction { show_dock: false, focus_terminal: false, close_terminal: false });
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn terminal_reuse_and_concurrency_matrix() {
        // No existing terminal -> always spawn new.
        for use_new in [false, true] {
            for allow_conc in [false, true] {
                assert_eq!(evaluate_terminal_reuse(use_new, allow_conc, None), ReuseOrNewAction::SpawnNew);
            }
        }
        // Running terminal -> skip unless allow_concurrent_runs is true.
        assert_eq!(evaluate_terminal_reuse(false, false, Some(ExistingTerminalState::Running)), ReuseOrNewAction::SkipAlreadyRunning);
        assert_eq!(evaluate_terminal_reuse(true, false, Some(ExistingTerminalState::Running)), ReuseOrNewAction::SkipAlreadyRunning);
        assert_eq!(evaluate_terminal_reuse(false, true, Some(ExistingTerminalState::Running)), ReuseOrNewAction::SpawnNew);
        assert_eq!(evaluate_terminal_reuse(true, true, Some(ExistingTerminalState::Running)), ReuseOrNewAction::SpawnNew);

        // Idle terminal -> reuse unless use_new_terminal is true.
        assert_eq!(evaluate_terminal_reuse(false, false, Some(ExistingTerminalState::Idle)), ReuseOrNewAction::ReuseExisting);
        assert_eq!(evaluate_terminal_reuse(false, true, Some(ExistingTerminalState::Idle)), ReuseOrNewAction::ReuseExisting);
        assert_eq!(evaluate_terminal_reuse(true, false, Some(ExistingTerminalState::Idle)), ReuseOrNewAction::SpawnNew);
        assert_eq!(evaluate_terminal_reuse(true, true, Some(ExistingTerminalState::Idle)), ReuseOrNewAction::SpawnNew);
    }
}
