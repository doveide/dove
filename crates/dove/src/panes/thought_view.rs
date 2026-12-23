//! A thought's full text, read-only, in a centre workspace tab: "Open thought →"
//! under a thought in the chat's work log. It renders Markdown by default (with
//! selectable text and clickable file/code links), offers a Formatted / Raw
//! toggle and Copy, and follows the thought live while the agent is still
//! thinking. Thoughts don't outlive dove, so a pane restored from a layout
//! removes itself.

use std::time::{Duration, Instant};

use dove_agents::{Item, ItemId};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelEvent, PanelState},
    h_flex,
    input::{Editor, EditorState},
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agents::{AgentSession, AgentSessionEvent},
    kit::{Btn, Segmented, spinner},
    panes::{
        PaneDeps,
        agents_panel::steps::thought::{format_markdown, markdown_for_display, stats_label},
    },
    theme::tokens,
};

pub const PANEL_NAME: &str = "dove.thought";

/// Characters of the thought's first line a tab title shows.
const LABEL_CHARS: usize = 36;

/// How long the Copy button reads "Copied" after clicking.
const COPIED_FOR: Duration = Duration::from_millis(1600);

pub struct ThoughtPanel {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    /// The session and thinking item shown; `None` for a pane restored from a
    /// layout.
    source: Option<(Entity<AgentSession>, ItemId)>,
    /// Rendered Markdown view of the full thought.
    markdown: Entity<TextViewState>,
    /// Read-only raw editor for inspecting exact unformatted thought text.
    editor: Entity<EditorState>,
    /// Whether raw text mode is active (`false`: rendered Markdown).
    raw: bool,
    /// Whether the thought is still actively streaming.
    live: bool,
    /// How long the thought took once finished, if known.
    took: Option<Duration>,
    /// The tab's label ("Thought · …" or "Thinking…").
    label: SharedString,
    /// Normalized thought text currently synced into `editor` (for Raw / Copy).
    shown: String,
    /// Display Markdown currently synced into `markdown`.
    shown_display: String,
    /// When the user last clicked Copy (for temporary "Copied" feedback).
    copied_at: Option<Instant>,
    _subscription: Option<Subscription>,
}

impl ThoughtPanel {
    /// Open thinking item `item` of `session` in a dedicated centre tab.
    pub fn new(deps: PaneDeps, session: Entity<AgentSession>, item: ItemId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe_in(&session, window, |this, _, event: &AgentSessionEvent, window, cx| {
            if matches!(
                event,
                AgentSessionEvent::TextAppended(_)
                    | AgentSessionEvent::ItemChanged(_)
                    | AgentSessionEvent::ItemsAdded(_)
                    | AgentSessionEvent::ItemsRemoved(_)
                    | AgentSessionEvent::StatusChanged
            ) {
                this.sync(window, cx);
            }
        });
        let mut this = Self::build(deps, Some((session, item)), Some(subscription), window, cx);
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
        let markdown = cx.new(|cx| TextViewState::markdown("", cx));
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("markdown")
                .line_number(true)
                .line_number_text_size(line_number_size)
                .soft_wrap(true)
                .default_value("")
        });
        editor.update(cx, |editor, cx| editor.set_readonly(true, cx));
        Self {
            deps,
            focus_handle: cx.focus_handle(),
            source,
            markdown,
            editor,
            raw: false,
            live: false,
            took: None,
            label: SharedString::new_static("Thought"),
            shown: String::new(),
            shown_display: String::new(),
            copied_at: None,
            _subscription: subscription,
        }
    }

    /// Whether this pane shows thinking item `item` of `session`.
    pub fn shows(&self, session: &Entity<AgentSession>, item: &str) -> bool {
        self.source.as_ref().is_some_and(|(shown, id)| shown == session && &**id == item)
    }

    /// The tab's label.
    pub fn label(&self) -> SharedString {
        self.label.clone()
    }

    /// Sync the Markdown view and raw editor with the session's thinking item.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((session, id)) = self.source.clone() else { return };
        let synced = {
            let session = session.read(cx);
            session.item_index(&id).and_then(|ix| match session.items().get(ix) {
                Some(Item::Thinking { text, .. }) => {
                    let live = session.is_working() && !session.is_held() && ix + 1 == session.items().len();
                    let took = (!live)
                        .then(|| {
                            let end = session.thought_end(&id).or_else(|| session.times().get(ix + 1).copied())?;
                            let start = *session.times().get(ix)?;
                            let dur = end.duration_since(start).ok()?;
                            let secs = (dur.as_millis() + 500) / 1000;
                            Some(if secs > 0 { Duration::from_secs(secs as u64) } else { dur })
                        })
                        .flatten();
                    Some((format_markdown(text), live, took))
                }
                _ => None,
            })
        };
        let Some((text, live, took)) = synced else {
            if self.live {
                self.live = false;
                self.label = label_of(&self.shown, false);
                cx.notify();
            }
            return;
        };

        let label = label_of(&text, live);
        let meta_changed = label != self.label || live != self.live || took != self.took;
        self.label = label;
        self.live = live;
        self.took = took;

        if text != self.shown {
            let display = markdown_for_display(&text);
            match display.strip_prefix(self.shown_display.as_str()) {
                Some(delta) if !self.shown_display.is_empty() => {
                    let delta = delta.to_string();
                    self.markdown.update(cx, |state, cx| state.push_str(&delta, cx));
                }
                _ => {
                    self.markdown.update(cx, |state, cx| state.set_text(&display, cx));
                }
            }
            self.editor.update(cx, |editor, cx| {
                let offset = editor.scroll_offset();
                editor.set_value(text.as_str(), window, cx);
                editor.set_scroll_offset(offset, cx);
            });
            self.shown = text;
            self.shown_display = display;
            cx.notify();
        } else if meta_changed {
            cx.notify();
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.shown.clone()));
        let now = Instant::now();
        self.copied_at = Some(now);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied_at == Some(now) {
                    this.copied_at = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.remove_panel(this, window, cx));
        });
    }
}

/// Tab title for a thought: "Thinking…" while streaming, else "Thought · …"
/// from its first non-empty line.
pub(crate) fn label_of(text: &str, live: bool) -> SharedString {
    if live {
        return SharedString::new_static("Thinking…");
    }
    let Some(line) = text.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return SharedString::new_static("Thought");
    };
    let clean = line.trim_start_matches(['#', '*', '-', '>', '`', ' ']).trim();
    let preview = if clean.is_empty() { line } else { clean };
    match preview.char_indices().nth(LABEL_CHARS) {
        Some((end, _)) => format!("Thought · {}…", preview[..end].trim_end()).into(),
        None => format!("Thought · {preview}").into(),
    }
}

/// Format a thought's duration cleanly ("<0.1s", "0.4s", "4s", "1m 12s").
fn format_duration(took: Duration) -> String {
    let secs = took.as_secs_f64();
    if took < Duration::from_millis(50) {
        "<0.1s".to_string()
    } else if secs < 9.95 && took.subsec_nanos() != 0 {
        format!("{secs:.1}s")
    } else if secs < 59.5 {
        format!("{}s", secs.round() as u64)
    } else {
        let secs = secs.round() as u64;
        match secs % 60 {
            0 => format!("{}m", secs / 60),
            rest => format!("{}m {rest}s", secs / 60),
        }
    }
}

impl EventEmitter<PanelEvent> for ThoughtPanel {}

impl Focusable for ThoughtPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ThoughtPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    /// A restored pane has nothing to show; it is removed when added.
    fn visible(&self, _: &App) -> bool {
        self.source.is_some()
    }

    fn on_added_to(&mut self, _: WeakEntity<gpui_kit::component::dock::TabGroup>, window: &mut Window, cx: &mut Context<Self>) {
        if self.source.is_none() {
            self.remove(window, cx);
        }
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for ThoughtPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(self.label.clone())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        h_flex().gap(px(7.)).child(Icon::new(IconName::Sparkles).small()).child(div().min_w_0().truncate().child(self.label.clone()))
    }
}

impl Render for ThoughtPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let copied = self.copied_at.is_some_and(|at| at.elapsed() < COPIED_FOR);
        let heading = if self.live { "Thinking…" } else { "Thought" };
        let mut meta_parts: Vec<String> = Vec::new();
        if let Some(took) = self.took {
            meta_parts.push(format_duration(took));
        }
        let stats = stats_label(&self.shown);
        if !stats.is_empty() {
            meta_parts.push(stats);
        }
        let meta = meta_parts.join(" · ");

        let this = cx.entity().downgrade();
        let mode_toggle = Segmented::new("thought-view-mode")
            .name("Thought view mode")
            .item_with("Formatted", None, None, Some("View rendered Markdown".into()))
            .item_with("Raw", None, None, Some("View raw thought text".into()))
            .selected(Some(usize::from(self.raw)))
            .on_select(move |ix, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    let raw = ix == 1;
                    if this.raw != raw {
                        this.raw = raw;
                        cx.notify();
                    }
                });
            });

        let copy_btn = Btn::new("thought-panel-copy", if copied { "Copied" } else { "Copy" })
            .icon(if copied { IconName::Check } else { IconName::Copy })
            .tooltip("Copy full thought")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy(cx)));

        let header = h_flex()
            .w_full()
            .flex_none()
            .gap(px(8.))
            .px(px(16.))
            .py(px(10.))
            .border_b_1()
            .border_color(t.border_subtle)
            .bg(t.surface_subtle)
            .child(if self.live {
                spinner(14., t.blue).into_any_element()
            } else {
                Icon::new(IconName::Sparkles).size(px(14.)).text_color(t.text_muted).into_any_element()
            })
            .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(heading))
            .when(!meta.is_empty(), |this| {
                this.child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(meta)))
            })
            .child(div().flex_1())
            .child(mode_toggle)
            .child(copy_btn);

        let body: AnyElement = if self.raw {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .pl(px(2.))
                .child(Editor::new(&self.editor).bordered(false).readonly(true).xsmall().line_height(t.editor_line_height).h_full())
                .into_any_element()
        } else {
            let base = self.source.as_ref().map(|(session, _)| session.read(cx).cwd().to_path_buf());
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(t.text)
                .child(crate::markdown_links::wire(
                    TextView::new(&self.markdown).px(px(24.)).py(px(18.)).scrollable(true).selectable(true),
                    base,
                    Some(self.deps.workspace.clone()),
                ))
                .into_any_element()
        };

        v_flex().id("dove-thought-view").track_focus(&self.focus_handle).size_full().child(header).child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn label_of_formats_live_empty_and_markdown_headings() {
        assert_eq!(label_of("anything", true).as_ref(), "Thinking…");
        assert_eq!(label_of("   \n  ", false).as_ref(), "Thought");
        assert_eq!(label_of("## Analyze the layout bug\nmore", false).as_ref(), "Thought · Analyze the layout bug");
        let long = "Let us carefully inspect every single work log row and make sure nothing moves horizontally";
        let label = label_of(long, false);
        assert!(label.starts_with("Thought · "), "{label}");
        assert!(label.ends_with('…'), "{label}");
    }

    #[test]
    fn format_duration_matches_step_timings() {
        assert_eq!(format_duration(Duration::from_millis(12)), "<0.1s");
        assert_eq!(format_duration(Duration::from_millis(400)), "0.4s");
        assert_eq!(format_duration(Duration::from_secs(4)), "4s");
        assert_eq!(format_duration(Duration::from_secs(75)), "1m 15s");
    }
}
