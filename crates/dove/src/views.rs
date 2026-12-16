//! A project's views: full-window layouts of its own panes. The top bar
//! switches between the four of the design (Code, Agents, Changes, Run),
//! and Binary while it is open (a binary open, or asked for); the Flow board, the
//! profiler and an agent run's orchestration are views too, opened from
//! Ctrl K.
//!
//! [`ViewKind::Code`] is the workspace's everyday layout. Each open view
//! keeps its own live dock area, so its panes stay alive while another view
//! is shown, and only the shown view is drawn. [`Views`] is the
//! bookkeeping: which views are open, which one is shown, and what happens
//! when one empties. The workspace owns the dock areas (crate::workspace).
//!
//! Views other than Code are not saved: they are rebuilt in their frame's
//! arrangement the next time they open, from the state their panes read
//! (the repository, the tasks, the debugger, the profiler, the board).

use std::any::TypeId;

use crate::{
    pages::{
        agents::AgentsPage,
        binary::{DocumentPanel, SidebarPanel, bottom::ToolPanel},
        run::RunPage,
    },
    panes::{
        flow::{FlowCardPanel, FlowPanel},
        orchestration::{lead::LeadPanel, needs::NeedsPanel, workers::WorkersPanel},
        profiler::{flame::ProfilePanel, source::HotSourcePanel, top::TopFunctionsPanel},
    },
};

/// One of a project's views.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ViewKind {
    /// Files, the editor, terminals and the agents panel: the layout that
    /// is saved per folder.
    Code,
    /// Every task on a board.
    Agents,
    /// Your changes and the agents', history, branches and pull requests.
    Changes,
    /// Tasks, tests, the debugger and what runs in the background.
    Run,
    /// The project's open binaries: a dock of their documents (C,
    /// assembly, graph, the Overview), the sidebar and the bottom panel.
    Binary,
    /// The Flow board and its card pane.
    Flow,
    /// The profile, its top functions and the hot source.
    Profiler,
    /// An agent run's lead, its workers and what needs you.
    Orchestration,
    /// The Settings page.
    Settings,
}

impl ViewKind {
    /// The name the automation harness reports.
    #[cfg(automation)]
    pub fn name(self) -> &'static str {
        match self {
            ViewKind::Code => "code",
            ViewKind::Agents => "agents",
            ViewKind::Changes => "changes",
            ViewKind::Run => "run",
            ViewKind::Binary => "binary",
            ViewKind::Flow => "flow",
            ViewKind::Profiler => "profiler",
            ViewKind::Orchestration => "orchestration",
            ViewKind::Settings => "settings",
        }
    }

    /// The id of the view's dock area. Code keeps the id its saved layouts
    /// were written under.
    pub fn dock_id(self) -> &'static str {
        match self {
            ViewKind::Code => "dove-main",
            ViewKind::Agents => "dove-view-agents",
            ViewKind::Changes => "dove-view-changes",
            ViewKind::Run => "dove-view-run",
            ViewKind::Binary => "dove-view-binary",
            ViewKind::Flow => "dove-view-flow",
            ViewKind::Profiler => "dove-view-profiler",
            ViewKind::Orchestration => "dove-view-orchestration",
            ViewKind::Settings => "dove-view-settings",
        }
    }
}

/// The view a pane of type `pane` belongs in: its tool's view for the
/// panes a tool view is built from, else Code (files, terminals, agents,
/// the debugger, disassembly, tests and problems: their frames show them in
/// the code layout).
pub fn home_of(pane: TypeId) -> ViewKind {
    let is = |types: &[TypeId]| types.contains(&pane);
    if is(&[TypeId::of::<crate::pages::changes::ChangesPage>()]) {
        ViewKind::Changes
    } else if is(&[TypeId::of::<AgentsPage>()]) {
        ViewKind::Agents
    } else if is(&[TypeId::of::<RunPage>()]) {
        ViewKind::Run
    } else if is(&[TypeId::of::<SidebarPanel>(), TypeId::of::<DocumentPanel>(), TypeId::of::<ToolPanel>()]) {
        ViewKind::Binary
    } else if is(&[TypeId::of::<crate::pages::settings::SettingsView>()]) {
        ViewKind::Settings
    } else if is(&[TypeId::of::<FlowPanel>(), TypeId::of::<FlowCardPanel>()]) {
        ViewKind::Flow
    } else if is(&[TypeId::of::<ProfilePanel>(), TypeId::of::<TopFunctionsPanel>(), TypeId::of::<HotSourcePanel>()]) {
        ViewKind::Profiler
    } else if is(&[TypeId::of::<LeadPanel>(), TypeId::of::<WorkersPanel>(), TypeId::of::<NeedsPanel>()]) {
        ViewKind::Orchestration
    } else {
        ViewKind::Code
    }
}

/// What a view's layout change asks for, from how many panes it has left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emptied {
    /// Panes remain, or the code view lost its last one: nothing to do
    /// (Code stays open, empty, until a block is added).
    No,
    /// A tool view lost its last pane: it closes, and Code shows if it was
    /// the shown one.
    Close,
}

/// What `kind` needs once it has `panes` panes left.
pub fn emptied(kind: ViewKind, panes: usize) -> Emptied {
    match (kind, panes) {
        (ViewKind::Code, _) | (_, 1..) => Emptied::No,
        (_, 0) => Emptied::Close,
    }
}

/// The open views of a project and the shown one. `S` is what each open
/// view keeps (the workspace's: its dock area and subscriptions). Code is
/// always open.
pub struct Views<S> {
    current: ViewKind,
    /// Open views in the order they opened, Code first.
    open: Vec<(ViewKind, S)>,
}

impl<S> Views<S> {
    /// Only Code, shown.
    pub fn new(code: S) -> Self {
        Self { current: ViewKind::Code, open: vec![(ViewKind::Code, code)] }
    }

    /// The shown view.
    pub fn current(&self) -> ViewKind {
        self.current
    }

    pub fn is_open(&self, kind: ViewKind) -> bool {
        self.open.iter().any(|(open, _)| *open == kind)
    }

    pub fn get(&self, kind: ViewKind) -> Option<&S> {
        self.open.iter().find(|(open, _)| *open == kind).map(|(_, slot)| slot)
    }

    pub fn get_mut(&mut self, kind: ViewKind) -> Option<&mut S> {
        self.open.iter_mut().find(|(open, _)| *open == kind).map(|(_, slot)| slot)
    }

    /// Code's slot.
    pub fn code(&self) -> &S {
        &self.open[0].1
    }

    /// The shown view's slot.
    pub fn shown(&self) -> &S {
        self.get(self.current).unwrap_or_else(|| self.code())
    }

    /// The open views, Code first.
    #[cfg(any(automation, test))]
    pub fn iter(&self) -> impl Iterator<Item = (ViewKind, &S)> {
        self.open.iter().map(|(kind, slot)| (*kind, slot))
    }

    /// The first open view whose slot satisfies `matches`.
    pub fn find(&self, mut matches: impl FnMut(&S) -> bool) -> Option<ViewKind> {
        self.open.iter().find(|(_, slot)| matches(slot)).map(|(kind, _)| *kind)
    }

    /// Open tool view `kind` with `slot`, without showing it; the slot of
    /// one already open is replaced and handed back. Code can't be
    /// reopened: `slot` comes back.
    pub fn open(&mut self, kind: ViewKind, slot: S) -> Option<S> {
        if kind == ViewKind::Code {
            return Some(slot);
        }
        match self.get_mut(kind) {
            Some(open) => Some(std::mem::replace(open, slot)),
            None => {
                self.open.push((kind, slot));
                None
            }
        }
    }

    /// Show `kind`. False when it already shows or isn't open.
    pub fn switch(&mut self, kind: ViewKind) -> bool {
        if kind == self.current || !self.is_open(kind) {
            return false;
        }
        self.current = kind;
        true
    }

    /// The view the shortcut (or command) that opens `kind` goes to: back
    /// to Code from `kind` itself, else `kind`.
    pub fn toggle_target(&self, kind: ViewKind) -> ViewKind {
        if self.current == kind { ViewKind::Code } else { kind }
    }

    /// Close tool view `kind`, handing back its slot; Code shows when it was
    /// the shown one. Code itself never closes.
    pub fn close(&mut self, kind: ViewKind) -> Option<S> {
        if kind == ViewKind::Code {
            return None;
        }
        let ix = self.open.iter().position(|(open, _)| *open == kind)?;
        if self.current == kind {
            self.current = ViewKind::Code;
        }
        Some(self.open.remove(ix).1)
    }

    /// Close every tool view (the folder changed), Code showing.
    pub fn close_all(&mut self) -> Vec<S> {
        self.current = ViewKind::Code;
        self.open.drain(1..).map(|(_, slot)| slot).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn switching_shows_only_open_views_and_toggles_back() {
        let mut views = Views::new("code");
        assert_eq!(views.current(), ViewKind::Code);
        assert!(!views.switch(ViewKind::Changes), "Git isn't open yet");
        assert_eq!(views.open(ViewKind::Changes, "git"), None);
        assert_eq!(views.current(), ViewKind::Code, "opening doesn't show it");
        assert!(views.switch(ViewKind::Changes));
        assert!(!views.switch(ViewKind::Changes), "already shown");
        assert_eq!(*views.shown(), "git");
        assert_eq!(*views.code(), "code");

        // Ctrl+Alt+G again goes back to Code; from Code it opens Git.
        assert_eq!(views.toggle_target(ViewKind::Changes), ViewKind::Code);
        assert_eq!(views.toggle_target(ViewKind::Profiler), ViewKind::Profiler);
        assert!(views.switch(ViewKind::Code));
        assert_eq!(views.toggle_target(ViewKind::Changes), ViewKind::Changes);

        // A second open replaces the slot (another orchestrated run).
        assert_eq!(views.open(ViewKind::Orchestration, "run 1"), None);
        assert_eq!(views.open(ViewKind::Orchestration, "run 2"), Some("run 1"));
        assert_eq!(views.get(ViewKind::Orchestration), Some(&"run 2"));
        assert_eq!(views.open(ViewKind::Code, "another"), Some("another"), "Code is never replaced");
        let kinds: Vec<ViewKind> = views.iter().map(|(kind, _)| kind).collect();
        assert_eq!(kinds, [ViewKind::Code, ViewKind::Changes, ViewKind::Orchestration]);
        assert_eq!(views.find(|slot| *slot == "run 2"), Some(ViewKind::Orchestration));
    }

    #[test]
    fn panes_belong_to_their_tools_view() {
        assert_eq!(home_of(TypeId::of::<crate::pages::changes::ChangesPage>()), ViewKind::Changes);
        assert_eq!(home_of(TypeId::of::<AgentsPage>()), ViewKind::Agents);
        assert_eq!(home_of(TypeId::of::<RunPage>()), ViewKind::Run);
        assert_eq!(home_of(TypeId::of::<SidebarPanel>()), ViewKind::Binary);
        assert_eq!(home_of(TypeId::of::<DocumentPanel>()), ViewKind::Binary);
        assert_eq!(home_of(TypeId::of::<ToolPanel>()), ViewKind::Binary);
        assert_eq!(home_of(TypeId::of::<FlowPanel>()), ViewKind::Flow);
        assert_eq!(home_of(TypeId::of::<FlowCardPanel>()), ViewKind::Flow);
        assert_eq!(home_of(TypeId::of::<ProfilePanel>()), ViewKind::Profiler);
        assert_eq!(home_of(TypeId::of::<TopFunctionsPanel>()), ViewKind::Profiler);
        assert_eq!(home_of(TypeId::of::<HotSourcePanel>()), ViewKind::Profiler);
        assert_eq!(home_of(TypeId::of::<LeadPanel>()), ViewKind::Orchestration);
        assert_eq!(home_of(TypeId::of::<WorkersPanel>()), ViewKind::Orchestration);
        assert_eq!(home_of(TypeId::of::<NeedsPanel>()), ViewKind::Orchestration);
        // Their frames show these inside the code layout.
        use crate::panes::{
            debug::panel::DebugPanel, disasm::asm::AsmPanel, file::FilePanel, problems::ProblemsPanel, terminal::TerminalPanel,
            tests::explorer::TestsPanel,
        };
        for pane in [
            TypeId::of::<FilePanel>(),
            TypeId::of::<TerminalPanel>(),
            TypeId::of::<DebugPanel>(),
            TypeId::of::<AsmPanel>(),
            TypeId::of::<TestsPanel>(),
            TypeId::of::<ProblemsPanel>(),
        ] {
            assert_eq!(home_of(pane), ViewKind::Code);
        }
    }

    #[test]
    fn closing_a_views_last_pane_goes_back_to_code() {
        assert_eq!(emptied(ViewKind::Changes, 2), Emptied::No);
        assert_eq!(emptied(ViewKind::Changes, 0), Emptied::Close);
        assert_eq!(emptied(ViewKind::Orchestration, 0), Emptied::Close);
        assert_eq!(emptied(ViewKind::Code, 0), Emptied::No, "Code never closes, and nothing is added to it");

        let mut views = Views::new("code");
        views.open(ViewKind::Profiler, "profiler");
        views.open(ViewKind::Changes, "git");
        views.switch(ViewKind::Changes);
        assert_eq!(views.close(ViewKind::Changes), Some("git"));
        assert_eq!(views.current(), ViewKind::Code, "the shown view closed: Code shows");
        assert!(!views.is_open(ViewKind::Changes));

        // Closing a view in the background leaves the shown one.
        views.open(ViewKind::Flow, "flow");
        views.switch(ViewKind::Flow);
        assert_eq!(views.close(ViewKind::Profiler), Some("profiler"));
        assert_eq!(views.current(), ViewKind::Flow);
        assert_eq!(views.close(ViewKind::Code), None);
        assert_eq!(views.close_all(), ["flow"]);
        assert_eq!(views.current(), ViewKind::Code);
        assert!(views.is_open(ViewKind::Code));
    }
}
