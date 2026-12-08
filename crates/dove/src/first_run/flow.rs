//! The first run's steps and how it ends, as a plain state machine the view
//! drives (no GPUI here, so it is tested on its own).
//!
//! The page shows five numbered steps at once (six on macOS, with
//! Permissions). Each starts as a proposal
//! (what dove found, or the default); answering it (picking a theme,
//! signing Flock in, installing a language) confirms it and its number
//! turns into a check. The actions row at the bottom chooses how the run
//! ends: open a folder, clone a repository (a URL field, then the clone)
//! or connect to a host (the host switcher takes over); Skip ends it from
//! anywhere. The first ending wins, and only an ending marks the first run
//! done.

/// A numbered step of the page, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Agents,
    Languages,
    Theme,
    Pace,
    Keys,
    /// macOS only, so it comes last and the others keep their numbers.
    Permissions,
}

impl Step {
    pub const ALL: [Step; 6] = [Step::Agents, Step::Languages, Step::Theme, Step::Pace, Step::Keys, Step::Permissions];

    /// The number its badge shows, from 1.
    pub fn number(self) -> usize {
        self as usize + 1
    }
}

/// How the first run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Skipped,
    OpenedFolder,
    Cloned,
    /// Went on to the host switcher.
    Connected,
}

/// What the actions row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// Open a folder, Clone a repository, Connect to a host.
    Choose,
    /// The repository URL field.
    Clone,
    /// `git clone` runs.
    Cloning,
}

#[derive(Clone, Debug)]
pub struct Flow {
    confirmed: [bool; Step::ALL.len()],
    start: Start,
    outcome: Option<Outcome>,
}

impl Default for Flow {
    fn default() -> Self {
        Self::new()
    }
}

impl Flow {
    pub fn new() -> Self {
        Self { confirmed: [false; Step::ALL.len()], start: Start::Choose, outcome: None }
    }

    /// The user answered `step`. Ignored once the run has ended.
    pub fn confirm(&mut self, step: Step) {
        if self.outcome.is_none() {
            self.confirmed[step as usize] = true;
        }
    }

    pub fn is_confirmed(&self, step: Step) -> bool {
        self.confirmed[step as usize]
    }

    /// How many steps are confirmed.
    #[cfg(test)]
    pub fn confirmed_count(&self) -> usize {
        self.confirmed.iter().filter(|confirmed| **confirmed).count()
    }

    pub fn start(&self) -> Start {
        self.start
    }

    #[cfg(test)]
    pub fn outcome(&self) -> Option<Outcome> {
        self.outcome
    }

    #[cfg(test)]
    pub fn is_finished(&self) -> bool {
        self.outcome.is_some()
    }

    /// Clone a repository: show the URL field. Only from the choice.
    pub fn begin_clone(&mut self) -> bool {
        self.goto(Start::Choose, Start::Clone)
    }

    /// The URL was submitted: the clone runs.
    pub fn clone_started(&mut self) -> bool {
        self.goto(Start::Clone, Start::Cloning)
    }

    /// The clone failed: back to the URL field to fix it.
    pub fn clone_failed(&mut self) -> bool {
        self.goto(Start::Cloning, Start::Clone)
    }

    /// Cancel the URL field: back to the choice. A running clone can't be
    /// cancelled this way (Skip stops it).
    pub fn cancel_start(&mut self) -> bool {
        self.goto(Start::Clone, Start::Choose)
    }

    /// End the run. The first ending wins: false when it already ended, or
    /// when `outcome` doesn't fit the actions row (a clone ends only from
    /// the running clone, a folder or a host only from the choice).
    pub fn finish(&mut self, outcome: Outcome) -> bool {
        if self.outcome.is_some() {
            return false;
        }
        let fits = match outcome {
            Outcome::Skipped => true,
            Outcome::OpenedFolder | Outcome::Connected => self.start == Start::Choose,
            Outcome::Cloned => self.start == Start::Cloning,
        };
        if fits {
            self.outcome = Some(outcome);
            self.start = Start::Choose;
        }
        fits
    }

    fn goto(&mut self, from: Start, to: Start) -> bool {
        if self.outcome.is_some() || self.start != from {
            return false;
        }
        self.start = to;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn steps_start_unconfirmed_and_confirm_one_at_a_time() {
        let mut flow = Flow::new();
        assert!(Step::ALL.iter().all(|step| !flow.is_confirmed(*step)));
        assert_eq!(Step::ALL.map(Step::number), [1, 2, 3, 4, 5, 6]);
        flow.confirm(Step::Theme);
        flow.confirm(Step::Theme);
        assert!(flow.is_confirmed(Step::Theme));
        assert!(!flow.is_confirmed(Step::Agents));
        assert_eq!(flow.confirmed_count(), 1);
        flow.confirm(Step::Keys);
        assert_eq!(flow.confirmed_count(), 2);
        flow.confirm(Step::Permissions);
        assert!(flow.is_confirmed(Step::Permissions));
        assert_eq!(flow.confirmed_count(), 3);
    }

    #[test]
    fn open_a_folder_ends_the_run_once() {
        let mut flow = Flow::new();
        assert!(flow.finish(Outcome::OpenedFolder));
        assert_eq!(flow.outcome(), Some(Outcome::OpenedFolder));
        // The first ending wins; nothing moves afterwards.
        assert!(!flow.finish(Outcome::Skipped));
        assert!(!flow.finish(Outcome::Connected));
        assert!(!flow.begin_clone());
        flow.confirm(Step::Pace);
        assert!(!flow.is_confirmed(Step::Pace));
        assert_eq!(flow.outcome(), Some(Outcome::OpenedFolder));
    }

    #[test]
    fn a_clone_goes_field_then_running_then_done() {
        let mut flow = Flow::new();
        // Not from the choice: there is no clone yet.
        assert!(!flow.clone_started());
        assert!(!flow.finish(Outcome::Cloned));
        assert!(flow.begin_clone());
        assert_eq!(flow.start(), Start::Clone);
        // The other ways in wait until the field is closed.
        assert!(!flow.finish(Outcome::OpenedFolder));
        assert!(!flow.finish(Outcome::Connected));
        assert!(flow.clone_started());
        assert_eq!(flow.start(), Start::Cloning);
        // A running clone isn't cancelled by Cancel.
        assert!(!flow.cancel_start());
        assert!(flow.clone_failed());
        assert_eq!(flow.start(), Start::Clone);
        assert!(flow.clone_started());
        assert!(flow.finish(Outcome::Cloned));
        assert_eq!(flow.outcome(), Some(Outcome::Cloned));
        assert_eq!(flow.start(), Start::Choose);
    }

    #[test]
    fn cancelling_the_url_field_goes_back_to_the_choice() {
        let mut flow = Flow::new();
        assert!(!flow.cancel_start());
        assert!(flow.begin_clone());
        assert!(flow.cancel_start());
        assert_eq!(flow.start(), Start::Choose);
        assert!(flow.finish(Outcome::Connected));
        assert!(flow.is_finished());
    }

    #[test]
    fn skip_ends_the_run_from_anywhere() {
        for setup in [
            (|_: &mut Flow| {}) as fn(&mut Flow),
            |flow| {
                flow.begin_clone();
            },
            |flow| {
                flow.begin_clone();
                flow.clone_started();
            },
        ] {
            let mut flow = Flow::new();
            setup(&mut flow);
            assert!(flow.finish(Outcome::Skipped));
            assert_eq!(flow.outcome(), Some(Outcome::Skipped));
            assert_eq!(flow.start(), Start::Choose);
            assert!(!flow.finish(Outcome::OpenedFolder));
        }
    }
}
