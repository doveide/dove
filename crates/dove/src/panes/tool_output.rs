//! A tool call's whole output, read-only, in an editor: "Show full output →"
//! under a command in the chat's work log, or a row of the watch view's
//! Activity. It follows the call while it runs. Calls don't outlive dove,
//! so a pane restored from a layout removes itself.

use dove_agents::{Item, ItemId, ToolCall};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelEvent, PanelState},
    h_flex,
    input::{Editor, EditorState},
};
use gpui_kit::*;

use crate::{
    agents::{AgentSession, AgentSessionEvent},
    panes::PaneDeps,
    theme::tokens,
};

pub const PANEL_NAME: &str = "dove.tool_output";

/// Characters of the command a tab shows.
const LABEL_CHARS: usize = 40;

pub struct ToolOutputPanel {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    /// The session and the call shown; `None` for a pane restored from a
    /// layout.
    source: Option<(Entity<AgentSession>, ItemId)>,
    editor: Entity<EditorState>,
    /// The command's first line, or the call's title, for the tab.
    label: SharedString,
    /// The output the editor holds, so an update that leaves it alone keeps
    /// the editor as it is.
    shown: String,
    _subscription: Option<Subscription>,
}

impl ToolOutputPanel {
    /// The output of call `call` of `session`.
    pub fn new(deps: PaneDeps, session: Entity<AgentSession>, call: ItemId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe_in(&session, window, |this, _, event: &AgentSessionEvent, window, cx| {
            if matches!(
                event,
                AgentSessionEvent::ItemChanged(_) | AgentSessionEvent::ItemsAdded(_) | AgentSessionEvent::ItemsRemoved(_)
            ) {
                this.sync(window, cx);
            }
        });
        let mut this = Self::build(deps, Some((session, call)), Some(subscription), window, cx);
        this.sync(window, cx);
        this
    }

    /// A pane restored from a layout: it removes itself when added.
    pub fn orphan(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(deps, None, None, window, cx)
    }

    fn build(
        deps: PaneDeps,
        source: Option<(Entity<AgentSession>, ItemId)>,
        subscription: Option<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let line_number_size = tokens(cx).line_number_size;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .line_number(true)
                .line_number_text_size(line_number_size)
                .soft_wrap(false)
                .default_value("")
        });
        editor.update(cx, |editor, cx| editor.set_readonly(true, cx));
        Self {
            deps,
            focus_handle: cx.focus_handle(),
            source,
            editor,
            label: SharedString::new_static("Output"),
            shown: String::new(),
            _subscription: subscription,
        }
    }

    /// Whether it shows call `call` of `session`.
    pub fn shows(&self, session: &Entity<AgentSession>, call: &str) -> bool {
        self.source.as_ref().is_some_and(|(shown, id)| shown == session && &**id == call)
    }

    /// The tab's label.
    pub fn label(&self) -> SharedString {
        self.label.clone()
    }

    /// Bring the editor up to the call's output, keeping where it is
    /// scrolled to.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((session, id)) = self.source.clone() else { return };
        let (label, output) = {
            let session = session.read(cx);
            let Some(Item::Tool(call)) = session.item_index(&id).and_then(|ix| session.items().get(ix)) else {
                return;
            };
            (label_of(call), dove_build::ansi::strip(&call.output).into_owned())
        };
        if label != self.label {
            self.label = label;
            cx.notify();
        }
        if output == self.shown {
            return;
        }
        self.editor.update(cx, |editor, cx| {
            let offset = editor.scroll_offset();
            editor.set_value(output.as_str(), window, cx);
            editor.set_scroll_offset(offset, cx);
        });
        self.shown = output;
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.remove_panel(this, window, cx));
        });
    }
}

/// A call's tab label: its command's first line, else its title's.
fn label_of(call: &ToolCall) -> SharedString {
    let text = call
        .input
        .as_ref()
        .and_then(|input| input.get("command"))
        .and_then(|command| command.as_str())
        .unwrap_or(&call.title);
    let text = text.strip_prefix("$ ").unwrap_or(text);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("Output");
    match line.char_indices().nth(LABEL_CHARS) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()).into(),
        None => SharedString::from(line.to_owned()),
    }
}

/// What a terminal is sent to have `command` typed in but not run: one line
/// as it is, several as one bracketed paste, so their line breaks don't run
/// them.
pub(crate) fn typed_command(command: &str) -> String {
    let command = command.trim_end_matches(['\n', '\r']);
    if command.contains('\n') {
        format!("\u{1b}[200~{command}\u{1b}[201~")
    } else {
        command.to_owned()
    }
}

impl EventEmitter<PanelEvent> for ToolOutputPanel {}

impl Focusable for ToolOutputPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ToolOutputPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    /// A restored pane has nothing to show; it is removed when added.
    fn visible(&self, _: &App) -> bool {
        self.source.is_some()
    }

    fn on_added_to(
        &mut self,
        _: WeakEntity<gpui_kit::component::dock::TabGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.source.is_none() {
            self.remove(window, cx);
        }
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for ToolOutputPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(self.label.clone())
    }

    /// Colour and weight come from the tab.
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap(px(7.))
            .child(Icon::new(IconName::SquareTerminal).small())
            .child(div().min_w_0().truncate().child(self.label.clone()))
    }
}

impl Render for ToolOutputPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div()
            .id("dove-tool-output")
            .track_focus(&self.focus_handle)
            .size_full()
            .pl(px(2.))
            .child(
                Editor::new(&self.editor)
                    .bordered(false)
                    .readonly(true)
                    .xsmall()
                    .line_height(t.editor_line_height)
                    .h_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_command_is_typed_in_but_not_run() {
        assert_eq!(typed_command("cargo test\n"), "cargo test");
        assert_eq!(typed_command("cd web &&\nnpm test"), "\u{1b}[200~cd web &&\nnpm test\u{1b}[201~");
    }
}
