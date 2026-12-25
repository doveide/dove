//! Settings › Guards: what watches the agents. Guards at all; the built-in
//! packs (each on or off, open to their guards); the project's and personal
//! guards with the file each lives in; each guard's stats (fires,
//! rewinds, pauses, false alarms); the latest firings of the open chats,
//! each with "This was wrong"; and the guard editor: the guard file with a
//! live test (sample text, stream, tool, path and model: does it match?).
//!
//! The data is the app's [`GuardLibrary`]; this page only draws it and
//! sends the user's changes there.

use std::{
    cell::RefCell,
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dove_agent::guards::{Guard, Sample, TestOutcome, backtest::Backtest};
use dove_agents::{GuardFiring, GuardId, GuardOrigin, GuardPauseMode, GuardResponse, GuardStats, GuardStream, GuardSuggestion};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agents::AgentStore,
    guards::{self as library, GuardLibrary},
    kit::{self, Color, DynamicSpacing, ElevationIndex, RadiusScale, TextScale},
    motion,
    panes::{agent::guard_subject, home_relative},
    theme::{Tokens, tokens},
};

const ROW_TITLE_SIZE: f32 = 13.5;
const ROW_IN: Duration = Duration::from_millis(200);
const ROW_LIFT: f32 = 4.;

fn card(t: &Tokens) -> Div {
    ElevationIndex::EditorSurface
        .apply(v_flex().w_full().rounded(RadiusScale::Xl.of(t)).overflow_hidden(), t)
        .border_color(Color::BorderStrong.resolve(t))
}

fn section(header: impl IntoElement, body: impl IntoElement) -> AnyElement {
    v_flex().flex_none().w_full().gap(px(8.)).child(header).child(body).into_any_element()
}

fn section_label(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().text_size(TextScale::Base.of(t)).font_weight(FontWeight::MEDIUM).text_color(Color::Muted.resolve(t)).child(text.into())
}

fn outline_button(id: impl Into<ElementId>, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .gap(DynamicSpacing::Base06.of(t))
        .px(px(11.))
        .py(px(5.))
        .rounded(RadiusScale::Lg.of(t))
        .bg(Color::Panel.resolve(t))
        .border_1()
        .border_color(Color::BorderStrong.resolve(t))
        .text_size(TextScale::Base.of(t))
        .text_color(Color::Default.resolve(t))
}

fn accent_button(id: impl Into<ElementId>, label: impl Into<SharedString>, enabled: bool, t: &Tokens) -> Stateful<Div> {
    let accent = Color::Accent.resolve(t);
    let hover = accent.opacity(0.88);
    div()
        .id(id)
        .flex_none()
        .px(px(11.))
        .py(px(5.))
        .rounded(RadiusScale::Lg.of(t))
        .bg(accent)
        .text_size(TextScale::Base.of(t))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(Color::OnAccent.resolve(t))
        .child(label.into())
        .map(|button| if enabled { button.cursor_pointer().hover(move |style| style.bg(hover)) } else { button.opacity(0.45) })
}

fn page_status(text: &'static str, loading: bool, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .py(px(40.))
        .justify_center()
        .gap(px(10.))
        .text_size(TextScale::Md.of(t))
        .text_color(Color::Muted.resolve(t))
        .when(loading, |status| status.child(kit::spinner(14., Color::Muted.resolve(t))))
        .child(text)
}

fn enter(element: impl IntoElement, id: &'static str, generation: u64, index: &mut usize, cx: &App) -> AnyElement {
    let delay = motion::stagger(*index, cx);
    let total = (delay + motion::duration(ROW_IN, cx)).max(Duration::from_millis(1));
    let id = ElementId::NamedInteger(id.into(), (generation << 16) | *index as u64);
    *index += 1;
    div()
        .relative()
        .flex_none()
        .w_full()
        .child(element)
        .with_animation(id, Animation::new(total), move |wrapper, t| {
            let t = motion::delayed(t, delay, total);
            let eased = 1. - (1. - t).powi(5);
            wrapper.opacity(eased).top(px(ROW_LIFT * (1. - eased)))
        })
        .into_any_element()
}

/// The latest firings the page lists.
const RECENT: usize = 6;
/// The editor's fields: the label column.
const LABEL_W: f32 = 64.;

/// What the guard editor edits.
struct Editor {
    /// The guard's id when it exists (else a new one).
    existing: Option<GuardId>,
    /// Its file (an existing file guard).
    path: Option<PathBuf>,
    origin: GuardOrigin,
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    sample: Entity<TextareaState>,
    tool: Entity<InputState>,
    file: Entity<InputState>,
    model: Entity<InputState>,
    stream: GuardStream,
    /// The parsed guard and the live test, or why the text isn't a guard.
    result: Result<(Guard, TestOutcome), String>,
    saving: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
    _save: Option<Task<()>>,
    /// The suggestion it edits (Edit on a "Make this a guard?" card).
    suggestion: Option<GuardSuggestion>,
    backtest: Option<BacktestView>,
}

/// The editor's backtest over the user's chats.
struct BacktestView {
    cancel: Arc<AtomicBool>,
    result: Option<Result<Backtest, SharedString>>,
    /// Hits open to their context.
    open: HashSet<String>,
    _task: Task<()>,
}

pub struct GuardsPage {
    library: Entity<GuardLibrary>,
    /// Bumped each time the page is shown, to replay the entrance.
    generation: u64,
    /// Packs open to their guards.
    open_packs: HashSet<Arc<str>>,
    editor: Option<Editor>,
    /// Where the controls a script clicks were painted (automation).
    targets: Rc<RefCell<Vec<(SharedString, Bounds<Pixels>)>>>,
    _subscriptions: Vec<Subscription>,
}

impl GuardsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let library = GuardLibrary::global(cx);
        let store = AgentStore::global(cx);
        let subscriptions = vec![
            cx.observe(&library, |this, _, cx| {
                this.retest(cx);
                cx.notify();
            }),
            // The latest firings come from the open chats.
            cx.observe(&store, |_, _, cx| cx.notify()),
        ];
        Self { library, generation: 0, open_packs: HashSet::new(), editor: None, targets: Rc::default(), _subscriptions: subscriptions }
    }

    /// The page was opened: read the guards of `root` again, replay the
    /// entrance.
    pub fn reload(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.generation += 1;
        let ids: Vec<Arc<str>> = recent_firings(cx).into_iter().map(|(firing, _)| firing.id).collect();
        self.library.update(cx, |library, cx| {
            library.reload(root, cx);
            library.check(ids, cx);
        });
        cx.notify();
    }

    /// Close the editor (the sheet hides or changes page).
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.editor.take().is_some() {
            cx.notify();
        }
    }

    /// Esc: close the editor. `false` when it wasn't open.
    pub fn escape(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.editor.is_some();
        self.close(cx);
        open
    }

    /// For scripted screenshots: whether the editor is open, the live
    /// test's verdict, and the window-px centres of the controls a script
    /// clicks, from the last paint.
    #[cfg(automation)]
    pub fn automation_state(&self, cx: &App) -> serde_json::Value {
        let targets: serde_json::Map<String, serde_json::Value> = self
            .targets
            .borrow()
            .iter()
            .map(|(name, bounds)| (name.to_string(), serde_json::json!([f32::from(bounds.center().x), f32::from(bounds.center().y)])))
            .collect();
        let library = self.library.read(cx);
        serde_json::json!({
            "loaded": library.is_loaded(),
            "guards": library.catalog().guards.len(),
            "editor": self.editor.as_ref().map(|editor| serde_json::json!({
                "guard": editor.existing.as_deref(),
                "matches": editor.result.as_ref().ok().map(|(_, outcome)| outcome.matches.len()),
                "error": editor.result.as_ref().err(),
                "backtest": editor.backtest.as_ref().map(|view| match &view.result {
                    None => serde_json::json!("running"),
                    Some(Ok(result)) => serde_json::json!({ "hits": result.hits.len(), "chats": result.chats }),
                    Some(Err(error)) => serde_json::json!({ "error": error.to_string() }),
                }),
            })),
            "targets": targets,
        })
    }

    /// Records where its parent is painted as automation target `name`.
    fn probe(&self, name: impl Into<SharedString>) -> AnyElement {
        let targets = self.targets.clone();
        let name = name.into();
        canvas(move |bounds, _, _| targets.borrow_mut().push((name, bounds)), |_, _, _, _| {}).absolute().size_full().into_any_element()
    }

    // The editor.

    /// Open the editor on guard `id`, on a suggested guard `draft`, or on a
    /// new project guard.
    fn open_editor(&mut self, id: Option<GuardId>, draft: Option<GuardSuggestion>, window: &mut Window, cx: &mut Context<Self>) {
        let library = self.library.read(cx);
        let guard = id.as_deref().and_then(|id| library.guard(id)).cloned();
        let path = guard.as_ref().and_then(|guard| guard.source.path.clone());
        let text = draft
            .as_ref()
            .map(|draft| draft.text.clone())
            .or_else(|| path.as_deref().and_then(|path| std::fs::read_to_string(path).ok()))
            .or_else(|| guard.as_ref().map(dove_agent::guards::guard_file_text))
            .unwrap_or_else(|| library::NEW_GUARD.to_owned());
        let origin = guard.as_ref().map_or(GuardOrigin::Project, |guard| guard.source.origin);
        let line = |value: &str, placeholder: String, window: &mut Window, cx: &mut Context<Self>| {
            let value = value.to_owned();
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                state.set_value(value, window, cx);
                state
            })
        };
        let shown_id = draft.as_ref().map(|draft| draft.guard.to_string()).or_else(|| id.as_deref().map(str::to_owned)).unwrap_or_default();
        // The live test starts inside the guard's own scope (a bash guard
        // tests a bash call, not an edit).
        let (stream, test_tool, test_path) = library::test_defaults(&library::scope_of(&text));
        let name = line(&shown_id, "no-box-leak".into(), window, cx);
        let tool = line(&test_tool, "edit".into(), window, cx);
        let file = line(&test_path, "src/lib.rs".into(), window, cx);
        let model = line("", model_placeholder(crate::tasks::default_model(cx).as_deref()), window, cx);
        let text_state = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).auto_grow(8, 18);
            state.set_value(text, window, cx);
            state
        });
        let sample = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(3, 8).placeholder("Paste what the agent wrote: a reply, or a tool call's text")
        });
        let mut subscriptions = Vec::new();
        for input in [&name, &tool, &file, &model] {
            subscriptions.push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.retest(cx);
                }
            }));
        }
        for area in [&text_state, &sample] {
            subscriptions.push(cx.subscribe(area, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.retest(cx);
                }
            }));
        }
        let focus = if id.is_some() { text_state.read(cx).focus_handle(cx) } else { name.read(cx).focus_handle(cx) };
        self.editor = Some(Editor {
            existing: id,
            path,
            origin,
            name,
            text: text_state,
            sample,
            tool,
            file,
            model,
            stream,
            result: Err(String::new()),
            saving: false,
            error: None,
            _subscriptions: subscriptions,
            _save: None,
            suggestion: draft,
            backtest: None,
        });
        focus.focus(window, cx);
        self.retest(cx);
        cx.notify();
    }

    /// Parse the editor's text and test it against the sample again.
    fn retest(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else { return };
        let read = |input: &Entity<InputState>| -> Option<String> {
            let value = input.read(cx).value().trim().to_string();
            (!value.is_empty()).then_some(value)
        };
        let id = read(&editor.name).unwrap_or_else(|| "new-guard".into());
        let tool = read(&editor.tool);
        let sample = Sample {
            text: editor.sample.read(cx).value().to_string(),
            stream: Some(editor.stream),
            tool: if editor.stream == GuardStream::Tool { tool } else { None },
            path: read(&editor.file).map(PathBuf::from),
            model: read(&editor.model),
            role: None,
            node: None,
        };
        let text = editor.text.read(cx).value().to_string();
        editor.result = library::try_guard(&id, &text, &sample);
        cx.notify();
    }

    fn set_stream(&mut self, stream: GuardStream, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.editor {
            editor.stream = stream;
        }
        self.retest(cx);
    }

    /// Save the guard: over its file, else as a new project (or personal)
    /// guard.
    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else { return };
        if editor.saving {
            return;
        }
        let id = editor.name.read(cx).value().trim().to_string();
        let text = editor.text.read(cx).value().to_string();
        let dir = match (&editor.path, editor.origin) {
            (Some(path), _) => path.parent().map(Path::to_path_buf),
            (None, GuardOrigin::Personal) => dove_agents::native::agent_dir().map(|dir| dove_agent::guards::personal_dir(&dir)),
            (None, _) => {
                let root = self.library.read(cx).root().map(Path::to_path_buf);
                root.and_then(|root| dove_agent::guards::project_dirs(&root).into_iter().next())
            }
        };
        let Some(dir) = dir else {
            editor.error = Some("Open a project to save a project guard, or save it as a personal one.".into());
            cx.notify();
            return;
        };
        // A renamed file guard: the old file goes once the new one is saved.
        let old = editor.path.clone().filter(|path| path.file_stem().and_then(|stem| stem.to_str()) != Some(id.as_str()));
        editor.saving = true;
        editor.error = None;
        let task = match editor.suggestion.clone() {
            // A suggestion, edited: saved as the user changed it, and done.
            Some(suggestion) => {
                let personal = editor.origin == GuardOrigin::Personal;
                self.library.update(cx, |library, cx| library.save_suggestion(&suggestion, personal, Some((id, text)), cx))
            }
            None => self.library.update(cx, |library, cx| library.save(dir, id, text, cx)),
        };
        editor._save = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        if let Some(old) = old {
                            this.library.update(cx, |library, cx| library.delete(old, cx));
                        }
                        this.editor = None;
                    }
                    Err(error) => {
                        if let Some(editor) = &mut this.editor {
                            editor.saving = false;
                            editor.error = Some(format!("{error:#}").into());
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.editor.as_ref().and_then(|editor| editor.path.clone()) else { return };
        self.library.update(cx, |library, cx| library.delete(path, cx));
        self.editor = None;
        cx.notify();
    }

    fn set_origin(&mut self, origin: GuardOrigin, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.editor
            && editor.path.is_none()
        {
            editor.origin = origin;
            cx.notify();
        }
    }

    // Drawing the list.

    fn render_master(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let catalog = self.library.read(cx).catalog();
        let (on, learn, pause_mode, timeout_secs) = (catalog.enabled, catalog.learn, catalog.pause_mode, catalog.pause_timeout_secs);
        let (library, learning, pausing) = (self.library.clone(), self.library.clone(), self.library.clone());
        let pause_desc: SharedString = match pause_mode {
            GuardPauseMode::AutoContinue => {
                format!("Waits {timeout_secs} s for your answer, then continues on its own so unattended runs don't stall.").into()
            }
            GuardPauseMode::Wait => "Holds the agent until you click Continue, Change approach, or Stop.".into(),
            GuardPauseMode::Nudge => "Never pauses. Sends the guard's reminder to the agent and keeps running.".into(),
        };
        let auto_label = format!("Continue after {timeout_secs} s");
        let pause_choices = [
            (GuardPauseMode::AutoContinue, SharedString::from(auto_label)),
            (GuardPauseMode::Wait, SharedString::new_static("Wait")),
            (GuardPauseMode::Nudge, SharedString::new_static("Never pause")),
        ];
        let hover_text = t.text_secondary;
        let pause_picker = h_flex()
            .id("guards-pause-mode")
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border)
            .when(!on, |picker| picker.opacity(0.5))
            .child(self.probe("pause-mode"))
            .children(pause_choices.into_iter().enumerate().map(|(ix, (mode, label))| {
                let active = pause_mode == mode;
                let pausing = pausing.clone();
                div()
                    .id(("guards-pause-mode-opt", ix))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .text_size(px(12.))
                    .tab_index(0)
                    .focus_visible(|style| style.text_color(t.accent))
                    .map(|segment| {
                        if active {
                            segment.bg(t.hover_bg).font_weight(FontWeight::MEDIUM).text_color(t.text)
                        } else {
                            segment.text_color(t.text_muted).cursor_pointer().hover(move |style| style.text_color(hover_text))
                        }
                    })
                    .on_click(move |_, _, cx| {
                        if !active {
                            pausing.update(cx, |library, cx| library.set_pause_mode(mode, cx));
                        }
                    })
                    .child(label)
            }));
        card(t)
            .child(row(
                "Guards".into(),
                Some(
                    "Step in when an agent loops, keeps failing the same way, or writes what a rule forbids: a nudge, a \
                     rewind before it runs, or a pause to ask you. dove never spends to fix it on its own."
                        .into(),
                ),
                Some(
                    switch("guards-all", on, t, Some(self.probe("all")), move |_, _, cx| {
                        library.update(cx, |library, cx| library.set_all_enabled(!on, cx))
                    })
                    .into_any_element(),
                ),
                false,
                t,
            ))
            .child(row("When a guard would pause".into(), Some(pause_desc), Some(pause_picker.into_any_element()), false, t))
            .child(row(
                "Learn from my corrections".into(),
                Some(
                    "When you deny a call and say why, throw an edit away, or tell an agent \u{201c}don't\u{201d}, a light \
                     model drafts a guard and asks you to keep it. Nothing is saved without your click; drafting costs a \
                     little and shows."
                        .into(),
                ),
                Some(
                    switch("guards-learn", learn && on, t, Some(self.probe("learn")), move |_, _, cx| {
                        learning.update(cx, |library, cx| library.set_learning(!learn, cx))
                    })
                    .into_any_element(),
                ),
                true,
                t,
            ))
    }

    /// Guards drafted from the user's corrections, waiting for a click.
    fn render_suggested(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let suggestions: Vec<GuardSuggestion> = self.library.read(cx).suggestions().cloned().collect();
        if suggestions.is_empty() {
            return None;
        }
        let count = suggestions.len();
        let hover = t.hover_bg;
        let rows = suggestions.into_iter().enumerate().map(|(ix, suggestion)| {
            let button = |name: &'static str, label: &'static str| {
                outline_button((name, ix), t)
                    .cursor_pointer()
                    .tab_index(0)
                    .focus_visible(|style| style.border_color(t.accent))
                    .hover(move |style| style.bg(hover))
                    .child(label)
            };
            let (project, personal, edit, dismiss) = (suggestion.clone(), suggestion.clone(), suggestion.clone(), suggestion.id.clone());
            let library = self.library.clone();
            let (save_lib, personal_lib, dismiss_lib) = (library.clone(), library.clone(), library);
            let meta = match suggestion.backtest_chats {
                0 => suggestion.summary.clone(),
                chats => format!("{} · would have fired in {} of your last {chats} chats", suggestion.summary, suggestion.backtest_hits),
            };
            h_flex()
                .w_full()
                .gap(px(12.))
                .py(px(10.))
                .px(px(16.))
                .items_center()
                .when(ix + 1 < count, |row| row.border_b_1().border_color(t.border))
                .child(Icon::new(IconName::ShieldPlus).size(px(14.)).text_color(t.accent))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(suggestion.name.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(t.text_secondary)
                                .child(SharedString::from(format!("\u{201c}{}\u{201d}", suggestion.because))),
                        )
                        .child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(meta))),
                )
                .child(button("guards-suggest-save", "Save to project").when(ix == 0, |b| b.child(self.probe("suggest-save-0"))).on_click(
                    move |_, _, cx| save_lib.update(cx, |library, cx| library.save_suggestion(&project, false, None, cx)).detach(),
                ))
                .child(button("guards-suggest-personal", "Save personal").on_click(move |_, _, cx| {
                    personal_lib.update(cx, |library, cx| library.save_suggestion(&personal, true, None, cx)).detach()
                }))
                .child(
                    button("guards-suggest-edit", "Edit").on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| this.open_editor(None, Some(edit.clone()), window, cx)),
                    ),
                )
                .child(
                    button("guards-suggest-dismiss", "Dismiss")
                        .on_click(move |_, _, cx| dismiss_lib.update(cx, |library, cx| library.dismiss_suggestion(dismiss.clone(), cx))),
                )
        });
        Some(section(section_label("Suggested from your corrections", t), card(t).children(rows)))
    }

    /// Backtest the editor's guard over the user's chats, off the UI
    /// thread; Stop cancels it.
    fn run_backtest(&mut self, cx: &mut Context<Self>) {
        let root = self.library.read(cx).root().map(Path::to_path_buf);
        let Some(editor) = &mut self.editor else { return };
        let Ok((guard, _)) = &editor.result else { return };
        let guard = guard.clone();
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        // A project guard reads the project's chats; a personal one, all.
        let project = (editor.origin != GuardOrigin::Personal).then_some(root).flatten();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let read = cx.background_executor().spawn(async move {
            let store = dove_agent::SessionStore::open(&agent_dir)?;
            let scope = dove_agent::guards::replay::Scope { cwd: project, ..Default::default() };
            dove_agent::guards::backtest::run(&store, &agent_dir, &guard, &scope, &stop)
        });
        let task = cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(view) = this.editor.as_mut().and_then(|editor| editor.backtest.as_mut()) {
                    view.result = Some(result.map_err(|error| format!("{error:#}").into()));
                }
                cx.notify();
            });
        });
        editor.backtest = Some(BacktestView { cancel, result: None, open: HashSet::new(), _task: task });
        cx.notify();
    }

    fn stop_backtest(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.editor.as_mut().and_then(|editor| editor.backtest.take()) {
            view.cancel.store(true, Ordering::Relaxed);
        }
        cx.notify();
    }

    /// Mark hit `at` of the backtest helpful, a false alarm, or neither.
    fn mark_hit(&mut self, at: usize, verdict: Option<bool>, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else { return };
        let Some(Ok((guard, _))) = Some(&editor.result) else { return };
        let guard_id = guard.id.clone();
        let Some(Some(Ok(result))) = editor.backtest.as_mut().map(|view| view.result.as_mut()) else { return };
        let Some(hit) = result.hits.get_mut(at) else { return };
        hit.verdict = verdict;
        let id = hit.id.clone();
        self.library.update(cx, |library, cx| library.mark_backtest_hit(guard_id, id, verdict, cx));
        cx.notify();
    }

    /// "Backtest on my chats": where the guard would have fired, each hit
    /// open to its context and markable helpful / false alarm.
    fn render_backtest(&self, editor: &Editor, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let hover = t.hover_bg;
        let can_run = editor.result.is_ok();
        let running = editor.backtest.as_ref().is_some_and(|view| view.result.is_none());
        let action = if running {
            outline_button("guards-backtest-stop", t)
                .cursor_pointer()
                .tab_index(0)
                .hover(move |style| style.bg(hover))
                .child(Icon::new(IconName::CircleStop).size(px(12.)).text_color(t.text_secondary))
                .child("Stop")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop_backtest(cx)))
        } else {
            outline_button("guards-backtest-run", t)
                .cursor_pointer()
                .tab_index(0)
                .hover(move |style| style.bg(hover))
                .when(!can_run, |button| button.opacity(0.5))
                .child(Icon::new(IconName::Play).size(px(12.)).text_color(t.text_secondary))
                .child(if editor.backtest.is_some() { "Run again" } else { "Backtest on my chats" })
                .child(self.probe("backtest"))
                .when(can_run, |button| button.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.run_backtest(cx))))
        };
        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .child(Icon::new(IconName::FlaskConical).size(px(14.)).text_color(t.text_secondary))
            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Backtest"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child("Would it have fired in your chats? No model is called."),
            )
            .child(action);
        let mut body = card(t).p(px(14.)).gap(px(10.)).child(header);
        let Some(view) = &editor.backtest else { return body.into_any_element() };
        let result = match &view.result {
            None => {
                return body
                    .child(div().text_size(px(12.5)).text_color(t.text_muted).child("Reading your last 30 chats…"))
                    .into_any_element();
            }
            Some(Err(error)) => return body.child(div().text_size(px(12.5)).text_color(t.danger).child(error.clone())).into_any_element(),
            Some(Ok(result)) => result,
        };
        let headline = dove_agent::guards::backtest::headline(result);
        body = body.child(
            h_flex()
                .gap(px(8.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(if result.hits.is_empty() { t.well_bg } else { t.warning.opacity(0.10) })
                .child(
                    Icon::new(if result.hits.is_empty() { IconName::CircleCheck } else { IconName::ShieldAlert })
                        .size(px(14.))
                        .text_color(if result.hits.is_empty() { t.text_muted } else { t.warning }),
                )
                .child(div().text_size(px(12.5)).text_color(t.text).child(SharedString::from(format!("It {headline}")))),
        );
        for (ix, hit) in result.hits.iter().enumerate().take(20) {
            let open = view.open.contains(&hit.id);
            let response = match hit.response {
                Some(GuardResponse::Nudge) => "would have nudged",
                Some(GuardResponse::Rewind) => "would have rewound",
                Some(GuardResponse::Pause) => "would have paused",
                None => "its judge would have checked",
            };
            let chat = hit.title.clone().unwrap_or_else(|| "Untitled chat".into());
            let agent = hit.agent.as_deref().map(|agent| format!(" · {agent}")).unwrap_or_default();
            let saved = if hit.usd_saved >= 0.005 { format!(" · ~{} saved", crate::agents::usd(hit.usd_saved)) } else { String::new() };
            let hit_id = hit.id.clone();
            let mark = |name: &'static str, label: &'static str, icon: IconName, value: bool| {
                let active = hit.verdict == Some(value);
                h_flex()
                    .id((name, ix))
                    .flex_none()
                    .gap(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .text_size(px(11.5))
                    .cursor_pointer()
                    .tab_index(0)
                    .text_color(if active { t.accent } else { t.text_muted })
                    .when(active, |chip| chip.bg(t.accent.opacity(0.12)))
                    .hover(move |style| style.bg(hover))
                    .child(Icon::new(icon).size(px(11.)))
                    .child(label)
                    .when(ix == 0, |chip| chip.child(self.probe(format!("{name}-0"))))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        // The mark, not the row it sits on (which opens the hit).
                        cx.stop_propagation();
                        this.mark_hit(ix, (!active).then_some(value), cx)
                    }))
            };
            let row = h_flex()
                .id(("guards-backtest-hit", ix))
                .w_full()
                .gap(px(8.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(view) = this.editor.as_mut().and_then(|editor| editor.backtest.as_mut())
                        && !view.open.remove(&hit_id)
                    {
                        view.open.insert(hit_id.clone());
                    }
                    cx.notify();
                }))
                .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(t.text_muted))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(1.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(t.text)
                                .child(SharedString::from(format!("{chat}{agent} · step {} · {response}{saved}", hit.step + 1))),
                        )
                        .child(
                            div()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(SharedString::from(hit.excerpt.lines().next().unwrap_or_default().to_owned())),
                        ),
                )
                .when(ix == 0, |row| row.child(self.probe("hit-0")))
                .child(mark("guards-backtest-helpful", "Helpful", IconName::ThumbsUp, true))
                .child(mark("guards-backtest-wrong", "False alarm", IconName::ThumbsDown, false));
            body = body.child(row);
            if open {
                let lines = hit.context.iter().map(|line| {
                    use dove_agent::guards::backtest::ContextKind;
                    let (label, color) = match line.kind {
                        ContextKind::User => ("you", t.accent),
                        ContextKind::Text => ("says", t.text_secondary),
                        ContextKind::Thinking => ("thinks", t.text_muted),
                        ContextKind::Call => ("runs", t.text_secondary),
                        ContextKind::Result => ("got", t.text_muted),
                        ContextKind::Error => ("failed", t.danger),
                    };
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .when(line.hit, |row| row.bg(t.warning.opacity(0.12)))
                        .child(div().flex_none().w(px(44.)).text_size(px(11.)).text_color(color).child(label))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.text)
                                .child(SharedString::from(line.text.clone())),
                        )
                });
                body = body.child(v_flex().w_full().gap(px(2.)).pl(px(20.)).py(px(4.)).children(lines));
            }
        }
        body.into_any_element()
    }

    fn render_packs(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let library = self.library.read(cx);
        let catalog = library.catalog();
        let all = catalog.enabled;
        let count = catalog.packs.len();
        let mut body = card(t);
        for (ix, pack) in catalog.packs.iter().enumerate() {
            let open = self.open_packs.contains(&pack.id);
            let fires: u64 = pack.guards.iter().filter_map(|id| library.stats(id)).map(|stats| stats.fires).sum();
            let on_count = pack.guards.iter().filter(|id| library.guard(id).is_some_and(|guard| guard.enabled)).count();
            let meta = format!(
                "{} · {on_count} of {} on · {}",
                pack.description,
                pack.guards.len(),
                match fires {
                    0 => "hasn't fired".to_owned(),
                    1 => "fired once".to_owned(),
                    n => format!("fired {n} times"),
                }
            );
            let toggle_pack = {
                let (pack_id, on) = (pack.id.clone(), pack.enabled);
                let library = self.library.clone();
                move |_: bool, _: &mut Window, cx: &mut App| {
                    library.update(cx, |library, cx| library.set_pack_enabled(pack_id.clone(), !on, cx))
                }
            };
            let pack_id = pack.id.clone();
            let hover = t.hover_bg;
            let header = h_flex()
                .id(("guards-pack", ix))
                .w_full()
                .gap(px(12.))
                .py(px(12.))
                .px(px(16.))
                .items_center()
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(|style| style.bg(hover))
                .hover(move |style| style.bg(hover))
                .when(open || ix + 1 < count, |row| row.border_b_1().border_color(t.border))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if !this.open_packs.remove(&pack_id) {
                        this.open_packs.insert(pack_id.clone());
                    }
                    cx.notify();
                }))
                .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(13.)).text_color(t.text_muted))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(px(ROW_TITLE_SIZE))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(pack.name.clone()),
                                )
                                .child(div().text_size(px(11.)).text_color(t.text_muted).child("built-in")),
                        )
                        .child(div().text_size(t.row_size).line_height(px(18.)).text_color(t.text_muted).child(meta)),
                )
                .child(switch(
                    ("guards-pack-switch", ix),
                    pack.enabled && all,
                    t,
                    (ix == 0).then(|| self.probe("pack-0")),
                    move |next, window, cx| toggle_pack(next, window, cx),
                ))
                .when(ix == 0, |row| row.child(self.probe("pack-0-row")));
            body = body.child(header);
            if open {
                let last_pack = ix + 1 == count;
                let guards: Vec<&Guard> = pack.guards.iter().filter_map(|id| library.guard(id)).collect();
                let n = guards.len();
                for (gix, guard) in guards.into_iter().enumerate() {
                    let last = last_pack && gix + 1 == n;
                    body =
                        body.child(self.render_guard(guard, ("guards-pack-guard", ix * 64 + gix), false, last, pack.enabled && all, t, cx));
                }
            }
        }
        section(section_label("Built-in packs · on by default", t), body)
    }

    /// The project's and personal guards, each source under its folder.
    fn render_files(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let library = self.library.read(cx);
        let catalog = library.catalog();
        let all = catalog.enabled;
        let root = library.root().map(Path::to_path_buf);
        let sources = [(GuardOrigin::Project, "Project", ".dove/guards"), (GuardOrigin::Personal, "Personal", "dove\\agent\\guards")];
        let mut body = card(t);
        let mut any = false;
        let mut index = 0;
        for (origin, title, folder) in sources {
            let guards: Vec<&Guard> = catalog.guards.iter().filter(|guard| guard.source.origin == origin).collect();
            if guards.is_empty() {
                continue;
            }
            let dir = guards[0].source.path.as_deref().and_then(Path::parent).map(|dir| shown_path(dir, root.as_deref()));
            body = body.child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(7.))
                    .bg(t.well_bg)
                    .border_b_1()
                    .border_color(t.border)
                    .when(any, |row| row.border_t_1())
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(title))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(dir.unwrap_or_else(|| folder.into())),
                    ),
            );
            any = true;
            let n = guards.len();
            for (gix, guard) in guards.into_iter().enumerate() {
                body = body.child(self.render_guard(guard, ("guards-file", index), true, gix + 1 == n, all, t, cx));
                index += 1;
            }
        }
        let hover = t.hover_bg;
        let new_row = h_flex()
            .id("guards-new-row")
            .w_full()
            .h(px(40.))
            .px(px(16.))
            .gap(px(8.))
            .border_t_1()
            .border_color(t.border)
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|style| style.bg(hover))
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_editor(None, None, window, cx)))
            .child(Icon::new(IconName::Plus).size(px(13.)).text_color(t.accent))
            .child(div().text_size(t.row_size).text_color(t.accent).child("New guard"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child("a markdown file: frontmatter, then the message"),
            );
        let body = if any {
            body.child(new_row)
        } else {
            body.child(div().w_full().px(px(16.)).py(px(14.)).text_size(t.row_size).line_height(px(18.)).text_color(t.text_muted).child(
                "No guard files yet. Put them in .dove/guards (this project) or your personal guards \
                         folder.",
            ))
            .child(new_row)
        };
        section(section_label("Your guards", t), body)
    }

    /// One guard: name, kind, what it does and where it lives, its stats,
    /// Edit (file guards) and its switch.
    #[allow(clippy::too_many_arguments)]
    fn render_guard(
        &self,
        guard: &Guard,
        id: (&'static str, usize),
        editable: bool,
        last: bool,
        live: bool,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        let library = self.library.read(cx);
        let root = library.root().map(Path::to_path_buf);
        let stats = library.stats(&guard.id);
        let about = if guard.description.is_empty() { library::ladder_text(guard) } else { guard.description.clone() };
        let path = guard.source.path.as_deref().map(|path| shown_path(path, root.as_deref()));
        let guard_id = guard.id.clone();
        let edit_id = guard.id.clone();
        let on = guard.enabled;
        let library_entity = self.library.clone();
        let hover = t.hover_bg;
        let probe = id.0 == "guards-file" && id.1 == 0;
        h_flex()
            .w_full()
            .gap(px(12.))
            .py(px(10.))
            .pl(px(if editable { 16. } else { 41. }))
            .pr(px(16.))
            .items_center()
            .when(!last, |row| row.border_b_1().border_color(t.border))
            .when(!live, |row| row.opacity(0.55))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(guard.name.clone()))
                            .child(kind_pill(guard, t)),
                    )
                    .child(div().truncate().text_size(px(12.)).text_color(t.text_secondary).child(about))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .min_w_0()
                            .children(path.map(|path| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.))
                                    .text_color(t.text_muted)
                                    .child(path)
                            }))
                            .child(stats_line(stats, t)),
                    ),
            )
            .when(editable, |row| {
                row.child(
                    outline_button((id.0, id.1 + 10_000), t)
                        .cursor_pointer()
                        .tab_index(0)
                        .focus_visible(|style| style.border_color(t.accent))
                        .hover(move |style| style.bg(hover))
                        .child(Icon::new(IconName::Pencil).size(px(12.)).text_color(t.text_secondary))
                        .child("Edit")
                        .when(probe, |button| button.child(self.probe("edit-0")))
                        .on_click(
                            cx.listener(move |this, _: &ClickEvent, window, cx| this.open_editor(Some(edit_id.clone()), None, window, cx)),
                        ),
                )
            })
            .child(switch(id, on, t, probe.then(|| self.probe("switch-0")), move |_, _, cx| {
                library_entity.update(cx, |library, cx| library.set_enabled(guard_id.clone(), !on, cx))
            }))
            .into_any_element()
    }

    /// The latest firings of the open chats, each with "This was wrong".
    fn render_recent(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let recent = recent_firings(cx);
        if recent.is_empty() {
            return None;
        }
        let library = self.library.read(cx);
        let count = recent.len();
        let rows = recent.into_iter().enumerate().map(|(ix, (firing, chat))| {
            let wrong = library.is_false_alarm(&firing.id);
            let color = if wrong {
                t.text_muted
            } else if firing.response == dove_agents::GuardResponse::Nudge {
                t.accent
            } else {
                t.warning
            };
            let outcome = crate::panes::agent::guard_outcome(&firing, None);
            let when = ago(firing.at);
            let id = firing.id.clone();
            let library_entity = self.library.clone();
            let hover = t.hover_bg;
            let action = if wrong {
                h_flex()
                    .id(("guards-recent-wrong", ix))
                    .flex_none()
                    .gap(px(5.))
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .cursor_pointer()
                    .tab_index(0)
                    .hover(move |style| style.bg(hover))
                    .child(Icon::new(IconName::Check).size(px(12.)))
                    .child("False alarm · Undo")
                    .on_click(move |_, _, cx| library_entity.update(cx, |library, cx| library.set_false_alarm(id.clone(), false, cx)))
            } else {
                outline_button(("guards-recent-wrong", ix), t)
                    .cursor_pointer()
                    .tab_index(0)
                    .focus_visible(|style| style.border_color(t.accent))
                    .hover(move |style| style.bg(hover))
                    .child(Icon::new(IconName::ThumbsDown).size(px(12.)).text_color(t.text_secondary))
                    .child("This was wrong")
                    .when(ix == 0, |button| button.child(self.probe("wrong-0")))
                    .on_click(move |_, _, cx| library_entity.update(cx, |library, cx| library.set_false_alarm(id.clone(), true, cx)))
            };
            h_flex()
                .w_full()
                .gap(px(12.))
                .py(px(10.))
                .px(px(16.))
                .items_center()
                .when(ix + 1 < count, |row| row.border_b_1().border_color(t.border))
                .child(Icon::new(IconName::ShieldCheck).size(px(14.)).text_color(color))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(13.))
                                .text_color(t.text)
                                .when(wrong, |text| text.line_through().text_color(t.text_muted))
                                .child(format!("{} · {outcome}", guard_subject(&firing))),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(format!("{chat} · {when} · {}", firing.name)),
                        ),
                )
                .child(action)
        });
        Some(section(section_label("Latest firings", t), card(t).children(rows)))
    }

    fn render_problems(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let library = self.library.read(cx);
        let problems = &library.catalog().problems;
        let error = library.error().cloned();
        if problems.is_empty() && error.is_none() {
            return None;
        }
        let root = library.root().map(Path::to_path_buf);
        let lines = problems
            .iter()
            .map(|problem| {
                let place = problem
                    .path
                    .as_deref()
                    .map(|path| shown_path(path, root.as_deref()))
                    .unwrap_or_else(|| problem.guard.as_deref().unwrap_or("a guard").to_owned().into());
                format!("{place}: {}", problem.error)
            })
            .chain(error.map(|error| error.to_string()))
            .map(|line| {
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(8.))
                    .child(div().pt(px(2.)).child(Icon::new(IconName::TriangleAlert).size(px(13.)).text_color(t.warning)))
                    .child(div().flex_1().min_w_0().text_size(t.row_size).line_height(px(18.)).text_color(t.text).child(line))
            });
        Some(section(section_label("Skipped", t), card(t).children(lines)))
    }

    // Drawing the editor.

    fn render_editor(&self, editor: &Editor, t: &Tokens, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let library = self.library.read(cx);
        let root = library.root().map(Path::to_path_buf);
        let title: SharedString = match &editor.existing {
            Some(id) => format!("Edit {id}").into(),
            None => "New guard".into(),
        };
        let place: SharedString = match (&editor.path, editor.origin) {
            (Some(path), _) => shown_path(path, root.as_deref()),
            (None, GuardOrigin::Personal) => "A personal guard: every project".into(),
            (None, _) => "A project guard: .dove/guards in this project".into(),
        };
        let hover = t.hover_bg;
        let back = h_flex()
            .id("guards-editor-back")
            .flex_none()
            .size(px(28.))
            .justify_center()
            .rounded(px(7.))
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|style| style.bg(hover))
            .hover(move |style| style.bg(hover))
            .child(Icon::new(IconName::ArrowLeft).size(px(16.)).text_color(t.text_secondary))
            .child(self.probe("back"))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)));
        let header = h_flex().w_full().gap(px(10.)).child(back).child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                .child(div().truncate().text_size(px(12.)).font_family(t.mono_font.clone()).text_color(t.text_muted).child(place)),
        );

        let focused = |handle: FocusHandle| handle.is_focused(window);
        let field = |state: &Entity<InputState>, mono: bool| {
            let on = focused(state.read(cx).focus_handle(cx));
            h_flex()
                .flex_1()
                .min_w_0()
                .h(px(30.))
                .px(px(10.))
                .rounded(px(8.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(if on { t.accent_border } else { t.border_strong })
                .when(mono, |field| field.font_family(t.mono_font.clone()))
                .child(Input::new(state).appearance(false).px_0().py_0().text_size(px(12.5)))
        };
        let area = |state: &Entity<TextareaState>, mono: bool| {
            let on = focused(state.read(cx).focus_handle(cx));
            div()
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(8.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(if on { t.accent_border } else { t.border_strong })
                .when(mono, |field| field.font_family(t.mono_font.clone()))
                .child(div().mx(px(-4.)).child(Textarea::new(state).appearance(false).xsmall().text_size(px(12.5))))
        };
        let label = |text: &'static str| div().flex_none().w(px(LABEL_W)).text_size(px(12.)).text_color(t.text_secondary).child(text);

        // Where a new guard goes.
        let where_row = editor.path.is_none().then(|| {
            let options = [(GuardOrigin::Project, "This project"), (GuardOrigin::Personal, "Personal")];
            let hover_text = t.text_secondary;
            h_flex().gap(px(10.)).child(label("Save in")).child(
                h_flex().p(px(2.)).gap(px(2.)).rounded(px(8.)).bg(t.raised_bg).border_1().border_color(t.border).children(
                    options.into_iter().enumerate().map(|(ix, (origin, text))| {
                        let active = editor.origin == origin;
                        div()
                            .id(("guards-editor-origin", ix))
                            .px(px(12.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .text_size(px(12.))
                            .tab_index(0)
                            .focus_visible(|style| style.text_color(t.accent))
                            .map(|segment| {
                                if active {
                                    segment.bg(t.hover_bg).font_weight(FontWeight::MEDIUM).text_color(t.text)
                                } else {
                                    segment.text_color(t.text_muted).cursor_pointer().hover(move |style| style.text_color(hover_text))
                                }
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_origin(origin, cx)))
                            .child(text)
                    }),
                ),
            )
        });

        let parsed: Div = match &editor.result {
            Ok((guard, _)) => {
                let mut parts = vec![format!("{} guard", library::kind_title(guard.kind)), library::ladder_text(guard)];
                if !guard.scope.is_empty() {
                    parts.push(format!("scope {}", guard.scope.join(", ")));
                }
                if !guard.models.is_empty() {
                    parts.push(format!("models {}", guard.models.join(", ")));
                }
                h_flex()
                    .gap(px(6.))
                    .child(Icon::new(IconName::CircleCheck).size(px(13.)).text_color(t.status_done))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(parts.join(" · ")))
            }
            Err(error) if error.is_empty() => div(),
            Err(error) => h_flex()
                .items_start()
                .gap(px(6.))
                .child(div().pt(px(2.)).child(Icon::new(IconName::CircleAlert).size(px(13.)).text_color(t.danger)))
                .child(div().flex_1().text_size(px(12.)).text_color(t.danger).child(error.clone())),
        };

        let streams = [(GuardStream::Text, "Reply"), (GuardStream::Thinking, "Thinking"), (GuardStream::Tool, "Tool call")];
        let hover_text = t.text_secondary;
        let stream_row = h_flex().gap(px(10.)).child(label("Written in")).child(
            h_flex().p(px(2.)).gap(px(2.)).rounded(px(8.)).bg(t.raised_bg).border_1().border_color(t.border).children(
                streams.into_iter().enumerate().map(|(ix, (stream, text))| {
                    let active = editor.stream == stream;
                    div()
                        .id(("guards-test-stream", ix))
                        .px(px(12.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .text_size(px(12.))
                        .tab_index(0)
                        .focus_visible(|style| style.text_color(t.accent))
                        .map(|segment| {
                            if active {
                                segment.bg(t.hover_bg).font_weight(FontWeight::MEDIUM).text_color(t.text)
                            } else {
                                segment.text_color(t.text_muted).cursor_pointer().hover(move |style| style.text_color(hover_text))
                            }
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_stream(stream, cx)))
                        .child(text)
                }),
            ),
        );
        let test = card(t)
            .p(px(14.))
            .gap(px(10.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(Icon::new(IconName::FlaskConical).size(px(14.)).text_color(t.text_secondary))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Live test"))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child("Would it fire on this?")),
            )
            .child(area(&editor.sample, true))
            .child(stream_row)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(10.))
                    .child(label("Tool"))
                    .child(div().w(px(120.)).flex_none().child(field(&editor.tool, true)))
                    .child(div().flex_none().text_size(px(12.)).text_color(t.text_secondary).child("Path"))
                    .child(field(&editor.file, true)),
            )
            .child(h_flex().w_full().gap(px(10.)).child(label("Model")).child(field(&editor.model, true)))
            .child(self.render_verdict(editor, t, cx));

        let can_save = editor.result.is_ok() && !editor.saving && !editor.name.read(cx).value().trim().is_empty();
        let save = accent_button("guards-editor-save", if editor.saving { "Saving…" } else { "Save" }, can_save, t)
            .tab_index(0)
            .child(self.probe("save"))
            .when(can_save, |button| button.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))));
        let cancel = outline_button("guards-editor-cancel", t)
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|style| style.border_color(t.accent))
            .hover(move |style| style.bg(hover))
            .child("Cancel")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)));
        let danger = t.danger;
        let delete = editor.path.is_some().then(|| {
            outline_button("guards-editor-delete", t)
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(|style| style.border_color(danger))
                .hover(move |style| style.text_color(danger))
                .child(Icon::new(IconName::Trash).size(px(13.)).text_color(t.text_secondary))
                .child("Delete file")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.delete(cx)))
        });
        let footer = h_flex()
            .w_full()
            .gap(px(8.))
            .children(delete)
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.danger).children(editor.error.clone()))
            .child(cancel)
            .child(save);

        v_flex()
            .w_full()
            .gap(px(14.))
            .child(header)
            .child(
                card(t)
                    .p(px(14.))
                    .gap(px(10.))
                    .child(h_flex().w_full().gap(px(10.)).child(label("Name")).child(field(&editor.name, true)))
                    .children(where_row)
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .gap(px(8.))
                                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Guard file"))
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(
                                        "frontmatter: condition, astCondition, scope, globs, models, roles, ladder, detector, judge; then the message",
                                    )),
                            )
                            .child(area(&editor.text, true)),
                    )
                    .child(parsed),
            )
            .child(test)
            .child(self.render_backtest(editor, t, cx))
            .child(footer)
            .into_any_element()
    }

    /// The live test's verdict: matches (with the matched text marked),
    /// doesn't apply (and why), or no match.
    fn render_verdict(&self, editor: &Editor, t: &Tokens, cx: &Context<Self>) -> Div {
        let line = |icon: IconName, color: Hsla, text: SharedString| {
            h_flex()
                .w_full()
                .gap(px(8.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(color.opacity(0.10))
                .child(Icon::new(icon).size(px(14.)).text_color(color))
                .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(t.text).child(text))
        };
        let (guard, outcome) = match &editor.result {
            Ok(result) => result,
            Err(_) => return line(IconName::CircleAlert, t.text_muted, "Fix the guard file to test it.".into()),
        };
        let sample = editor.sample.read(cx).value().to_string();
        let first = guard.ladder.first().map(|step| match step {
            dove_agents::GuardResponse::Nudge => "nudge it",
            dove_agents::GuardResponse::Rewind => "rewind before it runs",
            dove_agents::GuardResponse::Pause => "pause and ask you",
        });
        if !outcome.errors.is_empty() {
            return line(IconName::CircleAlert, t.danger, outcome.errors.join("; ").into());
        }
        if let Some(why) = &outcome.not_applicable {
            return line(IconName::CircleSlash, t.text_muted, format!("Doesn't apply: {why}").into());
        }
        if guard.kind != dove_agents::GuardKind::Pattern {
            return line(
                IconName::Info,
                t.text_muted,
                "Applies here. A behaviour or judge guard fires on what the agent does in a session, not on text.".into(),
            );
        }
        if sample.trim().is_empty() {
            return line(IconName::Info, t.text_muted, "Paste a sample to see whether it matches.".into());
        }
        let Some(hit) = outcome.matches.first() else {
            return line(IconName::CircleCheck, t.text_muted, "No match: it wouldn't fire.".into());
        };
        let verdict = format!(
            "Matches `{}`{}: it would {}.",
            hit.condition,
            if outcome.matches.len() > 1 { format!(" and {} more", outcome.matches.len() - 1) } else { String::new() },
            first.unwrap_or("fire")
        );
        // The sample with every match marked.
        let marks: Vec<(std::ops::Range<usize>, HighlightStyle)> = outcome
            .matches
            .iter()
            .filter(|hit| hit.span.end <= sample.len() && sample.is_char_boundary(hit.span.start) && sample.is_char_boundary(hit.span.end))
            .map(|hit| (hit.span.clone(), HighlightStyle { background_color: Some(t.warning.opacity(0.35)), ..Default::default() }))
            .collect();
        v_flex().w_full().gap(px(8.)).child(line(IconName::ShieldAlert, t.warning, verdict.into())).child(
            div()
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(8.))
                .bg(t.well_bg)
                .font_family(t.mono_font.clone())
                .text_size(px(12.))
                .text_color(t.text_secondary)
                .child(StyledText::new(SharedString::from(sample)).with_highlights(marks)),
        )
    }
}

/// Canonical `kit::toggle` switch with an optional layout probe child for tests.
fn switch(
    id: impl Into<ElementId>,
    on: bool,
    t: &Tokens,
    probe: Option<AnyElement>,
    flip: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    kit::toggle(id, on, t, flip).children(probe)
}

/// "Pattern", "Behaviour" or "Judge" on a faint tile.
fn kind_pill(guard: &Guard, t: &Tokens) -> Div {
    let color = match guard.kind {
        dove_agents::GuardKind::Pattern => t.accent,
        dove_agents::GuardKind::Behaviour => t.text_secondary,
        dove_agents::GuardKind::Judge => t.warning,
    };
    div()
        .flex_none()
        .px(px(6.))
        .rounded(px(5.))
        .bg(color.opacity(0.12))
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(library::kind_title(guard.kind))
}

/// "7 fires · 2 rewinds · 1 pause · 1 false alarm", or "hasn't fired".
fn stats_line(stats: Option<&GuardStats>, t: &Tokens) -> Div {
    let warn = stats.is_some_and(|stats| stats.false_alarms > 0 && stats.false_alarms * 3 >= stats.fires);
    div().flex_none().text_size(px(11.)).text_color(if warn { t.warning } else { t.text_muted }).child(stats_text(stats))
}

fn stats_text(stats: Option<&GuardStats>) -> String {
    let plural = |n: u64, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    let marked = stats.filter(|stats| stats.backtest_helpful + stats.backtest_false_alarms > 0).map(|stats| {
        format!("backtest: {} helpful, {}", stats.backtest_helpful, plural(stats.backtest_false_alarms, "false alarm", "false alarms"))
    });
    let Some(stats) = stats.filter(|stats| stats.fires > 0) else {
        return marked.map_or_else(|| "hasn't fired".to_owned(), |marked| format!("hasn't fired · {marked}"));
    };
    let mut parts = vec![plural(stats.fires, "fire", "fires")];
    if stats.nudges > 0 {
        parts.push(plural(stats.nudges, "nudge", "nudges"));
    }
    parts.push(plural(stats.rewinds, "rewind", "rewinds"));
    parts.push(plural(stats.pauses, "pause", "pauses"));
    if stats.auto_continues > 0 {
        parts.push(plural(stats.auto_continues, "auto-continue", "auto-continues"));
    }
    parts.push(plural(stats.false_alarms, "false alarm", "false alarms"));
    parts.extend(marked);
    parts.join(" · ")
}

/// A settings row: title, description and its control.
fn row(title: SharedString, description: Option<SharedString>, control: Option<AnyElement>, last: bool, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(20.))
        .py(px(12.))
        .px(px(16.))
        .items_center()
        .when(!last, |row| row.border_b_1().border_color(t.border))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(div().text_size(px(ROW_TITLE_SIZE)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                .children(
                    description
                        .map(|description| div().text_size(t.row_size).line_height(px(18.)).text_color(t.text_muted).child(description)),
                ),
        )
        .children(control.map(|control| div().flex_none().child(control)))
}

/// A path inside the project relative to it, else home-relative.
fn shown_path(path: &Path, root: Option<&Path>) -> SharedString {
    match root.and_then(|root| path.strip_prefix(root).ok()) {
        Some(rest) => rest.display().to_string().replace('\\', "/").into(),
        None => home_relative(path),
    }
}

/// The open chats' latest firings, newest first, with each chat's title.
fn recent_firings(cx: &App) -> Vec<(GuardFiring, SharedString)> {
    let mut firings: Vec<(GuardFiring, SharedString)> = AgentStore::read_global(cx)
        .sessions()
        .iter()
        .flat_map(|session| {
            let session = session.read(cx);
            let title = session.title();
            session.guards().iter().map(move |firing| (firing.clone(), title.clone()))
        })
        .collect();
    firings.sort_by_key(|(firing, _)| std::cmp::Reverse(firing.at));
    firings.truncate(RECENT);
    firings
}

/// "just now", "4m ago", "2h ago", "3d ago".
fn ago(at: i64) -> String {
    let then = UNIX_EPOCH + Duration::from_millis(at.max(0) as u64);
    let secs = SystemTime::now().duration_since(then).unwrap_or_default().as_secs();
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

impl Render for GuardsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        self.targets.borrow_mut().clear();
        if let Some(editor) = self.editor.take() {
            let element = self.render_editor(&editor, &t, window, cx);
            self.editor = Some(editor);
            return v_flex().w_full().child(element);
        }
        if !self.library.read(cx).is_loaded() {
            return v_flex().w_full().child(page_status("Looking for guards…", true, &t));
        }
        let mut parts: Vec<AnyElement> = vec![self.render_master(&t, cx).into_any_element()];
        parts.extend(self.render_suggested(&t, cx));
        parts.push(self.render_packs(&t, cx));
        parts.push(self.render_files(&t, cx));
        parts.extend(self.render_recent(&t, cx));
        parts.extend(self.render_problems(&t, cx));
        let generation = self.generation;
        let mut index = 0;
        v_flex()
            .w_full()
            .gap(px(16.))
            .children(parts.into_iter().map(|part| enter(part, "guards-settings-part", generation, &mut index, cx)))
    }
}

/// The live test's model field when empty: any model, naming the one
/// tasks run on as an example.
fn model_placeholder(model: Option<&str>) -> String {
    model.map_or_else(|| "any model".to_owned(), |model| format!("any model (e.g. {model})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn paths_in_the_project_are_relative_to_it() {
        let root = Path::new("C:/work/shop");
        assert_eq!(shown_path(Path::new("C:/work/shop/.dove/guards/no-box-leak.md"), Some(root)).as_ref(), ".dove/guards/no-box-leak.md");
    }

    #[test]
    fn stats_read_as_counts() {
        let stats = GuardStats { guard: "g".into(), fires: 7, rewinds: 2, pauses: 1, false_alarms: 1, ..Default::default() };
        assert_eq!(stats_text(Some(&stats)), "7 fires · 2 rewinds · 1 pause · 1 false alarm");
        assert_eq!(stats_text(None), "hasn't fired");
        assert!(ago(0).ends_with("d ago"));
    }

    #[test]
    fn the_model_field_names_the_model_in_use() {
        assert_eq!(model_placeholder(Some("venice/deepseek-v4-1-flash-1017")), "any model (e.g. venice/deepseek-v4-1-flash-1017)");
        assert_eq!(model_placeholder(None), "any model");
    }
}
