//! The desktop dock: a small glass dock on the Windows desktop with the
//! running agents, their progress, and anything that needs you, for when
//! Dove's window is minimized (frames 18773, 18863, 19034, 19841; settings
//! in frame 19138).
//!
//! [`DesktopDock`] is a global entity that decides when the dock shows:
//! never, always, or while Dove's main window is minimized and agents are
//! running (and a few seconds after the last one finishes, for its toast).
//! It owns the dock's window ([`view::DockView`]), opened on first show and
//! then hidden and shown, keeps the settings, and does what the dock asks
//! of the main window: restore it, maximize it, open the agents manager or
//! an agent.
//!
//! - [`snap`]: where the dock sits on a monitor, and where a drag lands.
//! - [`model`]: the rows, counts and toast events, from the agent store.
//! - [`view`]: the bar, its panel, cards and toasts, and dragging.
//! - [`overlay`]: the snap guides shown while dragging.
//! - [`platform`]: the Win32 side (placement, region, focus, notifications).
//! - [`watch`]: snapshots of every agent, for the rows and the events.
//! - [`notices`]: system notifications where the dock is not offered.
//! - [`page`]: `Settings · Desktop dock`.

mod model;
mod notices;
mod overlay;
mod page;
pub(crate) mod platform;
pub(crate) mod ring;
pub mod settings;
pub(crate) mod snap;
mod view;
mod watch;

use std::{sync::Arc, time::Instant};

use gpui_kit::*;

pub use page::DesktopDockPage;
pub use settings::DockSettings;

use self::{
    notices::SystemNotices,
    settings::ShowDock,
    view::{DockView, LINGER},
};
use crate::{
    actions::OpenAgentsManager,
    agents::{AgentSession, AgentStore, is_running},
    panes::PaneDeps,
    settings::{
        state,
        store::{self, Scope},
    },
};

/// How the dock brings Dove's window back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restore {
    /// At the size it had.
    LastSize,
    Maximized,
    /// With the agents manager open.
    AgentsManager,
}

struct GlobalDock(Entity<DesktopDock>);

impl Global for GlobalDock {}

pub struct DesktopDock {
    settings: DockSettings,
    /// Dove's main window, whether it is minimized, and whether it is the
    /// active window.
    main: Option<AnyWindowHandle>,
    main_hidden: bool,
    main_active: bool,
    /// System notifications, where the dock is not offered.
    notices: Option<SystemNotices>,
    dock: Option<(AnyWindowHandle, Entity<DockView>)>,
    /// When an agent was last seen running.
    last_running: Option<Instant>,
    /// Hides the dock once the linger after the last agent is over.
    linger: Option<Task<()>>,
    /// Tracks activation changes of the currently attached main window.
    main_activation: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl DesktopDock {
    /// Install the dock. Call after [`AgentStore::init`].
    pub fn init(cx: &mut App) {
        let settings = load_settings();
        let dock = cx.new(|cx| {
            let store = AgentStore::global(cx);
            Self {
                settings,
                main: None,
                main_hidden: false,
                main_active: false,
                notices: (!platform::supported()).then(|| SystemNotices::new(&store, cx)),
                dock: None,
                last_running: None,
                linger: None,
                main_activation: None,
                _subscriptions: vec![cx.observe(&store, |this: &mut Self, store, cx: &mut Context<Self>| {
                    this.sync_now(cx);
                    if let Some(notices) = &mut this.notices {
                        notices.refresh(&store, this.settings.notify, this.main, this.main_active, cx);
                    }
                })],
            }
        });
        cx.set_global(GlobalDock(dock));
        cx.on_window_closed(|cx, closed| Self::window_closed(closed, cx)).detach();
    }

    fn global(cx: &App) -> Option<Entity<DesktopDock>> {
        cx.try_global::<GlobalDock>().map(|dock| dock.0.clone())
    }

    /// Follow `window` as Dove's main window: the dock shows while it is
    /// minimized.
    pub fn attach_main(window: &mut Window, cx: &mut App) {
        let Some(dock) = Self::global(cx) else {
            return;
        };
        let handle = window.window_handle();
        dock.update(cx, |dock, cx| {
            dock.main = Some(handle);
            dock.main_hidden = !window.is_visible();
            dock.main_active = window.is_window_active();
            dock.main_activation = Some(cx.observe_window_activation(window, move |dock, window, _| {
                if dock.main == Some(handle) {
                    dock.main_active = window.is_window_active();
                }
            }));
        });
        // After the window is built: the dock may open a window of its own.
        cx.defer(Self::sync);
        window
            .observe_window_visibility(move |visibility, _, cx| {
                if let Some(dock) = Self::global(cx) {
                    dock.update(cx, |dock, cx| {
                        if dock.main == Some(handle) {
                            dock.main_hidden = !visibility.is_visible();
                            dock.sync_now(cx);
                        }
                    });
                }
            })
            .detach();
    }

    /// The settings as the dock uses them.
    pub fn settings(cx: &App) -> DockSettings {
        Self::global(cx).map_or_else(load_settings, |dock| dock.read(cx).settings.clone())
    }

    /// The dock's window while it is open (automation drives it).
    #[cfg(automation)]
    pub fn window(cx: &App) -> Option<AnyWindowHandle> {
        Self::global(cx)?.read(cx).dock.as_ref().map(|(handle, _)| *handle)
    }

    /// Change the settings: saved, applied to the dock and its visibility.
    pub fn update_settings(change: impl FnOnce(&mut DockSettings), cx: &mut App) {
        let Some(dock) = Self::global(cx) else {
            return;
        };
        dock.update(cx, |dock, cx| {
            change(&mut dock.settings);
            persist_preferences(&dock.settings, cx);
            if let Some((_, view)) = &dock.dock {
                let settings = dock.settings.clone();
                view.update(cx, |view, cx| view.set_settings(settings, cx));
            }
            dock.sync_now(cx);
        });
    }

    /// Remember where the dock was dropped. The view has already moved.
    pub(super) fn save_position(monitor: String, placement: snap::Placement, cx: &mut App) {
        let Some(dock) = Self::global(cx) else {
            return;
        };
        dock.update(cx, |dock, _| {
            dock.settings.monitor = Some(monitor.clone());
            dock.settings.positions.insert(monitor.clone(), placement);
            state::update(|stored| {
                stored.desktop_dock.monitor = Some(monitor);
                stored.desktop_dock.positions.insert(dock.settings.monitor.clone().unwrap_or_default(), placement);
            });
        });
    }

    /// The monitor the dock is on (or goes to): where it was last, if still
    /// connected, else the primary one.
    pub fn monitor_id(cx: &App) -> Option<String> {
        let monitors = platform::monitors();
        let last = Self::settings(cx).monitor;
        last.filter(|id| monitors.iter().any(|monitor| monitor.id == *id)).or_else(|| monitors.first().map(|monitor| monitor.id.clone()))
    }

    /// Re-check whether the dock should show.
    pub(super) fn sync(cx: &mut App) {
        if let Some(dock) = Self::global(cx) {
            dock.update(cx, |dock, cx| dock.sync_now(cx));
        }
    }

    fn sync_now(&mut self, cx: &mut Context<Self>) {
        let running = any_running(cx);
        if running {
            self.last_running = Some(Instant::now());
        }
        let shown = self.dock.as_ref().is_some_and(|(_, view)| view.read(cx).is_visible());
        let toasts = self.dock.as_ref().is_some_and(|(_, view)| view.read(cx).has_toasts());
        let lingering = self.last_running.is_some_and(|at| at.elapsed() < LINGER);
        let want = platform::supported()
            && self.main.is_some()
            && match self.settings.show {
                ShowDock::Off => false,
                ShowDock::Always => true,
                ShowDock::WhileAgentsRun => self.main_hidden && (running || (shown && (lingering || toasts))),
            };
        if want && !running && self.settings.show == ShowDock::WhileAgentsRun {
            // Check again when the linger is over.
            let wait = self.last_running.map_or(LINGER, |at| LINGER.saturating_sub(at.elapsed()));
            self.linger = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait + std::time::Duration::from_millis(50)).await;
                let _ = this.update(cx, |this, cx| this.sync_now(cx));
            }));
        }
        if want {
            if self.dock.is_none() {
                self.open(cx);
            }
            if let Some((_, view)) = &self.dock {
                view.update(cx, |view, cx| view.set_visible(true, cx));
            }
        } else if let Some((_, view)) = &self.dock {
            view.update(cx, |view, cx| view.set_visible(false, cx));
        }
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(400.), px(120.))))),
            titlebar: None,
            focus: false,
            show: false,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            // Transparent: the cards draw their own glass, capsule corners and
            // soft shadows. (The system's acrylic backdrop covers the whole
            // window rectangle on a DirectComposition window: a frosted slab
            // around the cards, whatever the window region says.)
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("dove".into()),
            // The dock is never the active window; keep its motion smooth.
            inactive_frame_interval: None,
            ..WindowOptions::default()
        };
        let settings = self.settings.clone();
        match gpui_kit::open_window(options, cx, move |window, cx| {
            window.set_window_title("Dove dock");
            cx.new(|cx| DockView::new(settings, window, cx))
        }) {
            Ok((handle, view)) => self.dock = Some((handle, view)),
            Err(err) => log::warn!("desktop dock: could not open its window: {err:#}"),
        }
    }

    fn window_closed(closed: WindowId, cx: &mut App) {
        let remaining_project = crate::projects::project_windows(cx).into_iter().find(|window| window.window_id() != closed);
        Self::handle_window_closed(closed, remaining_project, cx);
    }

    fn handle_window_closed(closed: WindowId, remaining_project: Option<AnyWindowHandle>, cx: &mut App) {
        let Some(dock) = Self::global(cx) else {
            return;
        };
        let (main, own) = {
            let dock = dock.read(cx);
            (dock.main, dock.dock.as_ref().map(|(handle, view)| (*handle, view.clone())))
        };
        if let Some((handle, _)) = &own
            && handle.window_id() == closed
        {
            dock.update(cx, |dock, _| dock.dock = None);
            return;
        }
        let Some(remaining_project) = remaining_project else {
            // The last project window closed: close the hidden/visible dock window
            // too so it never keeps `cx.windows()` non-empty and blocks app exit.
            dock.update(cx, |dock, _| {
                dock.main = None;
                dock.main_hidden = false;
                dock.main_active = false;
                dock.main_activation = None;
                dock.dock = None;
            });
            if let Some((handle, view)) = own {
                view.update(cx, |view, cx| view.close_overlay(cx));
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            return;
        };
        if main.is_some_and(|main| main.window_id() == closed)
            && remaining_project.update(cx, |_, window, cx| Self::attach_main(window, cx)).is_err()
        {
            dock.update(cx, |dock, _| {
                dock.main = None;
                dock.main_hidden = false;
                dock.main_active = false;
                dock.main_activation = None;
            });
        }
    }

    /// Bring Dove's window back, as `how` says.
    pub fn restore_main(how: Restore, cx: &mut App) {
        let Some(main) = Self::global(cx).and_then(|dock| dock.read(cx).main) else {
            return;
        };
        let _ = main.update(cx, |_, window, cx| {
            window.activate_window();
            match how {
                Restore::LastSize => {}
                Restore::Maximized => {
                    if !window.is_maximized() {
                        window.zoom_window();
                    }
                }
                Restore::AgentsManager => {
                    window.defer(cx, |window, cx| window.dispatch_action(Box::new(OpenAgentsManager), cx));
                }
            }
        });
    }

    /// Bring Dove's window back on `session`'s task in the agents panel:
    /// worker `worker`'s own chat, or the task's for `None`.
    pub fn open_agent(session: Entity<AgentSession>, worker: Option<Arc<str>>, cx: &mut App) {
        Self::restore_main(Restore::LastSize, cx);
        let Some(main) = Self::global(cx).and_then(|dock| dock.read(cx).main) else {
            return;
        };
        let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else {
            return;
        };
        let _ = main.update(cx, |_, window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_agent_chat(session, worker, window, cx));
        });
    }
}

/// Whether any session, or any of its workers, is starting, working or
/// waiting on you.
fn any_running(cx: &App) -> bool {
    AgentStore::read_global(cx).sessions().iter().any(|session| {
        let session = session.read(cx);
        session.needs_you() || is_running(session.status()) || session.subagents().iter().any(|agent| is_running(&agent.status))
    })
}

/// Keep the theme's window colour off the root of `window` (the component
/// layer paints it under every window's content): the dock's windows and
/// the driving windows (`crate::driving`) are transparent but for their
/// cards. Called as they render, or once as they open.
pub(crate) fn transparent_root(window: &mut Window, cx: &mut App) {
    let Some(Some(root)) = window.root::<gpui_kit::base::Root>() else {
        return;
    };
    let clear: Fill = transparent_black().into();
    root.update(cx, |root, cx| {
        let style = root.style();
        if style.background.as_ref() != Some(&clear) {
            style.background = Some(clear);
            // The root's last frame is reused until it is told it changed.
            cx.notify();
        }
    });
}

/// Load dock preferences from the settings store and combine with monitor
/// placement geometry from `state.json`.
fn load_settings() -> DockSettings {
    let mut settings: DockSettings = store::get(crate::pages::settings::agents::DOCK_SETTINGS_ID, None);
    let placement = state::read(|stored| stored.desktop_dock.clone());
    settings.monitor = placement.monitor;
    settings.positions = placement.positions;
    settings
}

/// Save the dock's user preferences through the unified settings store
/// (monitor geometry is kept in `state.json` and skipped during serialization).
fn persist_preferences(settings: &DockSettings, cx: &mut App) {
    let default_with_pos =
        DockSettings { monitor: settings.monitor.clone(), positions: settings.positions.clone(), ..DockSettings::default() };
    let value = if *settings == default_with_pos { None } else { serde_json::to_value(settings).ok() };
    store::set(crate::pages::settings::agents::DOCK_SETTINGS_ID, &Scope::User, value, cx);
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn closing_main_window_attaches_remaining_project_window() {
        let cx = gpui_test::TestAppContext::single();
        let (first, second) = cx.update(|cx| {
            AgentStore::init(cx);
            DesktopDock::init(cx);
            let first: AnyWindowHandle = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    DesktopDock::attach_main(window, cx);
                    cx.new(|_| EmptyView)
                })
                .expect("the test platform opens windows")
                .into();
            let second: AnyWindowHandle =
                cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)).expect("the test platform opens windows").into();
            (first, second)
        });
        cx.run_until_parked();

        // Simulate stale state on the closing main window before promoting the secondary window.
        let (expected_hidden, expected_active) = cx.update(|cx| {
            let dock = DesktopDock::global(cx).expect("dock initialized");
            dock.update(cx, |dock, _| {
                dock.main_hidden = true;
                dock.main_active = false;
            });
            let (visible, active) = second.update(cx, |_, window, _| (window.is_visible(), window.is_window_active())).unwrap();
            DesktopDock::handle_window_closed(first.window_id(), Some(second), cx);
            (!visible, active)
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let dock = DesktopDock::global(cx).expect("dock initialized");
            let dock = dock.read(cx);
            assert_eq!(dock.main, Some(second));
            assert_eq!(dock.main_hidden, expected_hidden);
            assert_eq!(dock.main_active, expected_active);
            assert!(dock.main_activation.is_some());
        });

        // Closing the final project window clears main tracking state.
        cx.update(|cx| DesktopDock::handle_window_closed(second.window_id(), None, cx));
        cx.update(|cx| {
            let dock = DesktopDock::global(cx).expect("dock initialized");
            let dock = dock.read(cx);
            assert_eq!(dock.main, None);
            assert!(!dock.main_hidden);
            assert!(!dock.main_active);
            assert!(dock.main_activation.is_none());
        });
    }
}
