//! A terminal pane: hosts a [`dove_terminal::TerminalView`] running the
//! default shell, or a shell on the folder's remote host, kept by the
//! persistence daemon (see [`crate::remote::terminal`]), or showing an
//! agent's service ([`TerminalPanel::service`]).

use std::{
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex, PoisonError, mpsc},
};

use dove_agent::tools::service::{FeedEvent, ServiceFeed};

use dove_terminal::{StreamEvent, StreamLink, TerminalEvent, TerminalView};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, Theme,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};

use gpui_kit::*;

use crate::{
    actions::SplitDown,
    panes::{PaneDeps, TerminalState, Tool, Tools, home_relative, panel_state},
    theme::tokens,
};

pub const PANEL_NAME: &str = "dove.terminal";

pub struct TerminalPanel {
    cwd: PathBuf,
    view: Result<Entity<TerminalView>, SharedString>,
    /// The daemon block behind the view, when the daemon runs.
    session: Option<u64>,
    /// The build of the daemon that owns it.
    daemon: Option<String>,
    /// The folder the block belongs to.
    group: PathBuf,
    focus_handle: FocusHandle,
    /// The grid size the header last drew, and its "120×14" label.
    size_label: ((usize, usize), SharedString),
    tools: Tools,
    /// The process id of the agent service the pane shows.
    service: Option<u32>,
    _subscriptions: Vec<Subscription>,
}

impl TerminalPanel {
    pub fn new(deps: PaneDeps, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::resume(deps, cwd, None, None, None, window, cx)
    }

    /// A pane for block `session` of the daemon of build `daemon` (with
    /// grid `size`) when it still runs, else for a fresh shell in `cwd`.
    pub fn resume(
        deps: PaneDeps,
        cwd: PathBuf,
        session: Option<u64>,
        daemon: Option<String>,
        size: Option<(u16, u16)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let style = tokens(cx).terminal_style();
        let group = deps.project.read(cx).root().to_path_buf();
        let opened =
            crate::remote::terminal::open(&cwd, &group, session, daemon.as_deref(), size, style, window, cx)
                .map_err(|err| SharedString::from(format!("{err:#}")));
        let (session, daemon) =
            opened.as_ref().ok().map(|opened| (opened.session, opened.daemon.clone())).unwrap_or_default();
        let view = opened.map(|opened| opened.view);
        Self::with_view(deps, cwd, group, view, session, daemon, cx)
    }

    /// A pane showing an agent's service: its output so far and as it
    /// comes, and a line typed here (Enter) goes to its stdin. The service
    /// belongs to the agent's session; closing the pane leaves it running.
    pub fn service(deps: PaneDeps, feed: ServiceFeed, cx: &mut Context<Self>) -> Self {
        let style = tokens(cx).terminal_style();
        let group = deps.project.read(cx).root().to_path_buf();
        let cwd = feed.cwd().to_path_buf();
        let (sender, events) = mpsc::channel();
        let (replay, feed_events) = feed.subscribe();
        let _ = sender.send(StreamEvent::Replay(crlf(&replay, &mut false)));
        let forward = sender.clone();
        let forwarded = std::thread::Builder::new().name("dove-service-view".into()).spawn(move || {
            let mut after_cr = replay.last() == Some(&b'\r');
            for event in feed_events {
                let event = match event {
                    FeedEvent::Output(bytes) => StreamEvent::Output(crlf(&bytes, &mut after_cr)),
                    FeedEvent::Exited(code) => StreamEvent::Exited(code.unwrap_or(-1)),
                };
                if forward.send(event).is_err() {
                    return;
                }
            }
        });
        let link = Arc::new(ServiceLink { feed: feed.clone(), echo: sender, line: Mutex::default() });
        let view = forwarded
            .map_err(anyhow::Error::from)
            .and_then(|_| {
                TerminalView::attach_stream(link, events.into_iter(), (120, 24), feed.name().to_owned().into(), Some(cwd.clone()), style, cx)
            })
            .map_err(|err| SharedString::from(format!("{err:#}")));
        let mut panel = Self::with_view(deps, cwd, group, view, None, None, cx);
        panel.service = Some(feed.pid());
        panel
    }

    fn with_view(
        deps: PaneDeps,
        cwd: PathBuf,
        group: PathBuf,
        view: Result<Entity<TerminalView>, SharedString>,
        session: Option<u64>,
        daemon: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        if let Ok(view) = &view {
            subscriptions.push(cx.subscribe(view, |_, _, event: &TerminalEvent, cx| match event {
                TerminalEvent::TitleChanged | TerminalEvent::Exited => cx.notify(),
                TerminalEvent::Bell => {}
            }));
            // Follow theme switches.
            subscriptions.push(cx.observe_global::<Theme>(|this, cx| {
                let style = tokens(cx).terminal_style();
                if let Ok(view) = &this.view {
                    view.update(cx, |view, cx| view.set_style(style, cx));
                }
            }));
        }
        let weak = cx.weak_entity();
        let workspace = deps.workspace.clone();
        let id = cx.entity_id();
        let tools: Tools = Rc::new([
            Tool {
                id: "terminal-new-tab",
                icon: IconName::Plus,
                label: "New terminal tab",
                run: Box::new(move |window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| {
                        workspace.new_terminal_tab_beside(id, window, cx)
                    });
                }),
            },
            Tool {
                id: "terminal-split",
                icon: IconName::Rows2,
                label: "Split down",
                run: Box::new(move |window, cx| {
                    // Split this pane, not whichever one has focus.
                    let _ = weak.update(cx, |this, cx| this.focus_handle(cx).focus(window, cx));
                    window.dispatch_action(Box::new(SplitDown), cx);
                }),
            },
        ]);
        Self {
            cwd,
            view,
            session,
            daemon,
            group,
            focus_handle: cx.focus_handle(),
            size_label: ((0, 0), SharedString::default()),
            tools,
            service: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn terminal(&self) -> Option<&Entity<TerminalView>> {
        self.view.as_ref().ok()
    }

    /// The process id of the agent service the pane shows, if it shows one.
    pub fn service_pid(&self) -> Option<u32> {
        self.service
    }

    pub fn shell_name(&self, cx: &App) -> Option<SharedString> {
        self.terminal().map(|view| view.read(cx).shell_name())
    }

    /// New tab and split down, for the header.
    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }
}

/// `\n` as `\r\n` (the service writes to a pipe, not a terminal, so nothing
/// turned its line ends into a carriage return and a line feed).
/// `after_cr`: the last byte seen was `\r`, carried across chunks.
fn crlf(bytes: &[u8], after_cr: &mut bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 16);
    for &byte in bytes {
        if byte == b'\n' && !*after_cr {
            out.push(b'\r');
        }
        out.push(byte);
        *after_cr = byte == b'\r';
    }
    out
}

/// Input typed into a service's pane: a pipe has no line discipline, so
/// the line is kept and echoed here and sent on Enter.
struct ServiceLink {
    feed: ServiceFeed,
    echo: mpsc::Sender<StreamEvent>,
    line: Mutex<Vec<u8>>,
}

impl StreamLink for ServiceLink {
    fn write(&self, bytes: &[u8]) {
        let mut line = self.line.lock().unwrap_or_else(PoisonError::into_inner);
        let mut echo = Vec::new();
        for &byte in bytes {
            match byte {
                b'\r' | b'\n' => {
                    echo.extend_from_slice(b"\r\n");
                    line.push(b'\n');
                    let _ = self.feed.write(&line);
                    line.clear();
                }
                // Backspace / Delete.
                0x08 | 0x7f => {
                    if line.pop().is_some() {
                        echo.extend_from_slice(b"\x08 \x08");
                    }
                }
                // Other control keys and escape sequences (arrows) mean
                // nothing to a pipe.
                0x00..=0x1f => {}
                _ => {
                    line.push(byte);
                    echo.push(byte);
                }
            }
        }
        if !echo.is_empty() {
            let _ = self.echo.send(StreamEvent::Output(echo));
        }
    }

    fn resize(&self, _columns: u16, _lines: u16) {}
}

impl EventEmitter<PanelEvent> for TerminalPanel {}

impl Focusable for TerminalPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.view {
            Ok(view) => view.focus_handle(cx),
            Err(_) => self.focus_handle.clone(),
        }
    }
}

impl BasePanel for TerminalPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, cx: &App) -> PanelState {
        let view = self.terminal().map(|view| view.read(cx));
        let cwd = view
            .and_then(|view| view.working_directory().cloned())
            .unwrap_or_else(|| self.cwd.clone());
        let size = view.map(|view| view.grid_size()).map(|(cols, rows)| (cols as u16, rows as u16));
        let state = TerminalState { cwd: Some(cwd), session: self.session, daemon: self.daemon.clone(), size };
        panel_state(PANEL_NAME, &state)
    }

    /// Closing the tab closes the daemon block behind it (a folder switch
    /// leaves it running; see [`crate::remote::terminal::removed`]).
    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        crate::remote::terminal::removed(self.session.take(), self.daemon.take(), &self.group, cx);
    }
}

impl Panel for TerminalPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        self.shell_name(cx)
    }

    /// The shell, with its icon in clay while it runs. Colour and weight of
    /// the name come from the tab.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (name, exited) = match self.terminal() {
            Some(view) => {
                let view = view.read(cx);
                (view.shell_name(), view.exit_status().is_some())
            }
            None => ("terminal".into(), true),
        };
        h_flex()
            .gap(px(7.))
            .max_w(px(260.))
            .overflow_hidden()
            .child(
                Icon::new(IconName::SquareTerminal)
                    .small()
                    .text_color(if exited { t.text_muted } else { t.accent }),
            )
            .child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(name),
            )
    }

    /// The grid size (what the status bar's shell entry became), with the
    /// shell's title and working directory in its tooltip.
    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let view = self.terminal()?.read(cx);
        let grid = view.grid_size();
        let title = view.title();
        let cwd = home_relative(view.working_directory().unwrap_or(&self.cwd));
        if self.size_label.0 != grid {
            self.size_label = (grid, format!("{}×{}", grid.0, grid.1).into());
        }
        Some(
            div()
                .id("terminal-size")
                .font_family(t.mono_font.clone())
                .text_size(t.status_size)
                .text_color(t.text_muted)
                .child(self.size_label.1.clone())
                .managed_tooltip(move |window, cx| {
                    Tooltip::new(format!("{title} · {cwd}")).build(window, cx)
                }),
        )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for TerminalPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        match &self.view {
            // The view pads its body itself.
            Ok(view) => div().size_full().child(view.clone()).into_any_element(),
            Err(error) => v_flex()
                .id("terminal-error")
                .track_focus(&self.focus_handle)
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .text_color(t.text_muted)
                .child(Icon::new(IconName::SquareTerminal).large())
                .child("The shell could not be started")
                .child(div().text_color(t.danger).child(error.clone()))
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn service_output_gets_carriage_returns_once() {
        let mut after_cr = false;
        assert_eq!(crlf(b"a\nb\r\nc\r", &mut after_cr), b"a\r\nb\r\nc\r");
        // The `\r` ended the last chunk: its `\n` is in this one.
        assert_eq!(crlf(b"\nd\n", &mut after_cr), b"\nd\r\n");
    }
}
