//! Chat history: the earlier Flock chats of the project, newest first, as
//! a glass card over the agent block. Opened from the block's ⋯ menu, the
//! palette's "Chat history" or `/resume` typed in the composer (`/resume
//! text` filters it).
//!
//! A row shows the chat's title (its first prompt when it has none), when
//! it was last active, its model and how many messages it holds. The
//! project's chats are those whose folder is the project's or inside it,
//! or inside another worktree of the same repository; "All projects" shows
//! the rest too, with their folder. A search field filters by title,
//! model and folder. Picking a row opens the chat; the pencil renames it in
//! place and the bin deletes it (asked first, through [`Confirm`]).
//!
//! Keyboard: ↑/↓ move, ↵ opens (or ends a rename), Esc closes (or cancels
//! a rename). The chats come from `dove.db` ([`SessionStore::chats`]) and
//! the worktrees from `git worktree list`, both off the UI thread.
//!
//! [`SessionStore::chats`]: dove_agent::SessionStore::chats

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use chrono::{Datelike as _, Local, TimeZone as _};
use dove_agent::ChatSummary;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{clip, first_line, flock::short_model};
use crate::{
    chrome::confirm::Confirm,
    motion,
    panes::{
        SELECT_EASE, ease, ease_id,
        flow::{git::parse_worktrees, run::git},
        home_relative, mix,
    },
    theme::{Tokens, tokens},
};

/// The most chats read from `dove.db`.
const CHAT_LIMIT: usize = 500;
/// The card's widest.
const MAX_WIDTH: f32 = 560.;
const ROW_H: f32 = 48.;
const SEARCH_H: f32 = 32.;
/// How long the card takes to fade and rise in.
const OPEN_EASE: Duration = Duration::from_millis(160);
/// How far it rises.
const RISE: f32 = 8.;
/// A title is cut to this many characters.
const TITLE_MAX: usize = 90;

/// One earlier chat.
#[derive(Clone, Debug, PartialEq)]
pub struct Chat {
    /// Flock's session id in `dove.db`.
    pub id: Arc<str>,
    pub title: SharedString,
    /// The folder it ran in.
    pub cwd: PathBuf,
    /// Unix milliseconds.
    pub updated_at: i64,
    /// The model's short id (`opus-5-5`).
    pub model: Option<SharedString>,
    pub messages: u64,
    /// Short badge label when imported from an external tool (`Pi`, `Claude`, `Codex`, `OpenCode`).
    pub source: Option<SharedString>,
    /// Title, model, source, and folder, lower case, for the search.
    haystack: String,
}

impl Chat {
    pub fn new(summary: ChatSummary) -> Self {
        let title: SharedString = match summary.session.title.as_deref().map(str::trim) {
            Some(title) if !title.is_empty() => clip(title, TITLE_MAX),
            _ => match summary.first_prompt.as_deref().map(first_line) {
                Some(prompt) if !prompt.is_empty() => clip(prompt, TITLE_MAX),
                _ => SharedString::new_static("Untitled chat"),
            },
        };
        let model = summary.model.as_deref().map(|model| SharedString::from(short_model(model)));
        let source = summary
            .source
            .as_deref()
            .and_then(dove_agents::sessions::SourceKind::parse)
            .filter(|kind| *kind != dove_agents::sessions::SourceKind::DoveBackup)
            .map(|kind| SharedString::new_static(kind.short_label()));
        let cwd = summary.session.cwd;
        let haystack = format!(
            "{} {} {} {}",
            title.to_lowercase(),
            model.as_deref().unwrap_or_default().to_lowercase(),
            source.as_deref().unwrap_or_default().to_lowercase(),
            cwd.to_string_lossy().to_lowercase()
        );
        Self {
            id: summary.session.id,
            title,
            cwd,
            updated_at: summary.session.updated_at,
            model,
            messages: summary.messages,
            source,
            haystack,
        }
    }
}

/// Whether a chat that ran in `cwd` belongs to the project whose folders
/// (its root and its repository's other worktrees) are `roots`: it ran in
/// one of them or inside one.
pub(crate) fn in_project(cwd: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| dove_os::paths::within(root, cwd))
}

/// The chats to list, by index: the project's (every one with `all`) whose
/// title, model or folder holds every word of `query`, newest first.
pub(crate) fn visible(chats: &[Chat], roots: &[PathBuf], all: bool, query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut shown: Vec<usize> = chats
        .iter()
        .enumerate()
        .filter(|(_, chat)| all || in_project(&chat.cwd, roots))
        .filter(|(_, chat)| words.iter().all(|word| chat.haystack.contains(word.as_str())))
        .map(|(ix, _)| ix)
        .collect();
    shown.sort_by_key(|ix| std::cmp::Reverse(chats[*ix].updated_at));
    shown
}

/// The row `shown` (indexes into `chats`) highlights at first: the newest
/// chat other than `current` (the one the block shows, which ↵ would only
/// show again), else the first.
pub(crate) fn first_pick(chats: &[Chat], shown: &[usize], current: Option<&Arc<str>>) -> Option<usize> {
    shown.iter().position(|ix| current != Some(&chats[*ix].id)).or_else(|| (!shown.is_empty()).then_some(0))
}

/// Drops chat `id` from `chats`, keeping `shown` (indexes into `chats`) and
/// `selected` (an index into `shown`) pointing at the same chats; a deleted
/// highlighted row hands the highlight to its neighbour, the one below it or
/// else the one above.
pub(crate) fn remove_chat(chats: &mut Vec<Chat>, shown: &mut Vec<usize>, selected: &mut Option<usize>, id: &str) {
    let Some(at) = chats.iter().position(|chat| &*chat.id == id) else { return };
    chats.remove(at);
    let row = shown.iter().position(|ix| *ix == at);
    shown.retain(|ix| *ix != at);
    for ix in shown.iter_mut().filter(|ix| **ix > at) {
        *ix -= 1;
    }
    if let Some(row) = row {
        *selected = match *selected {
            Some(sel) if sel == row => shown.len().checked_sub(1).map(|last| row.min(last)),
            Some(sel) if sel > row => Some(sel - 1),
            other => other,
        };
    }
}

/// When a chat was last active, as the list says it: `just now`, `12m
/// ago`, `3h ago`, `yesterday`, `4d ago`, then the date (`3 Mar`, with the
/// year when it isn't this one).
pub(crate) fn when(updated_ms: i64, now_ms: i64) -> String {
    let minutes = (now_ms - updated_ms).max(0) / 60_000;
    match minutes {
        0 => "just now".into(),
        1..=59 => format!("{minutes}m ago"),
        60..=1439 => format!("{}h ago", minutes / 60),
        1440..=2879 => "yesterday".into(),
        2880..=10079 => format!("{}d ago", minutes / 1440),
        _ => {
            let (Some(then), Some(now)) = (Local.timestamp_millis_opt(updated_ms).single(), Local.timestamp_millis_opt(now_ms).single())
            else {
                return String::new();
            };
            if then.year() == now.year() { then.format("%-d %b").to_string() } else { then.format("%-d %b %Y").to_string() }
        }
    }
}

/// "1 message", "12 messages".
fn messages_label(count: u64) -> String {
    if count == 1 { "1 message".into() } else { format!("{count} messages") }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
}

/// The project's folders: `root` and the other worktrees of its repository.
fn project_roots(root: &Path) -> Vec<PathBuf> {
    let mut roots = vec![root.to_path_buf()];
    if let Ok(out) = git(root, &["worktree", "list", "--porcelain"]) {
        for (tree, _) in parse_worktrees(&out) {
            if !roots.iter().any(|known| dove_os::paths::same_path(known, &tree)) {
                roots.push(tree);
            }
        }
    }
    roots
}

#[derive(Clone, Debug)]
pub enum ChatHistoryEvent {
    /// Open this chat.
    Open(Chat),
    /// The user confirmed deleting this chat; it is deleted next. A session
    /// showing it should close first.
    Deleting(Arc<str>),
    /// The user renamed this chat.
    Renamed { id: Arc<str>, title: SharedString },
    /// Esc, the close button or a click outside.
    Dismissed,
}

enum Load {
    Loading,
    Loaded,
    Failed(SharedString),
}

/// A row being renamed.
struct Renaming {
    id: Arc<str>,
    input: Entity<InputState>,
}

pub struct ChatHistory {
    /// The project's folder.
    root: PathBuf,
    /// Its name, for the header.
    project: SharedString,
    /// The project's folders (see [`in_project`]); the root alone until
    /// the worktrees are read.
    roots: Vec<PathBuf>,
    chats: Vec<Chat>,
    load: Load,
    /// Every project's chats, not only this one's.
    all: bool,
    search: Entity<InputState>,
    /// What is listed, by index into `chats`.
    shown: Vec<usize>,
    /// The highlighted row, by index into `shown`.
    selected: Option<usize>,
    /// The chat the block shows now.
    current: Option<Arc<str>>,
    renaming: Option<Renaming>,
    /// A delete is being asked about: a click on the confirm card doesn't
    /// put the history away (the delete reports through it).
    confirming: bool,
    opened: Instant,
    follows_composer: bool,
    /// ↵ came before the chats were read: open the highlighted one once
    /// they are.
    open_when_loaded: bool,
    scroll: ScrollHandle,
    _load: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ChatHistoryEvent> for ChatHistory {}

impl Focusable for ChatHistory {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        Focusable::focus_handle(self.search.read(cx), cx)
    }
}

impl ChatHistory {
    /// The history of the project at `root` (named `project`); `current`
    /// is the chat the block shows, `query` what to filter by.
    /// `follows_composer`: the composer's `/resume` drives it, so a click
    /// in the composer doesn't put it away.
    pub fn new(
        root: PathBuf,
        project: SharedString,
        current: Option<Arc<str>>,
        query: &str,
        follows_composer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search chats…"));
        search.update(cx, |state, cx| state.set_value(query.to_string(), window, cx));
        let subscriptions = vec![cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.refilter(cx);
            }
        })];
        let mut this = Self {
            roots: vec![root.clone()],
            root,
            project,
            chats: Vec::new(),
            load: Load::Loading,
            all: false,
            search,
            shown: Vec::new(),
            selected: None,
            current,
            renaming: None,
            opened: Instant::now(),
            scroll: ScrollHandle::new(),
            confirming: false,
            follows_composer,
            open_when_loaded: false,
            _load: None,
            _subscriptions: subscriptions,
        };
        this.reload(true, cx);
        this
    }

    /// Put the caret in the search field.
    pub fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Filter by `query` (what follows the composer's `/resume`).
    pub fn set_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.read(cx).value() != query {
            self.search.update(cx, |state, cx| state.set_value(query.to_string(), window, cx));
            self.refilter(cx);
        }
    }

    /// The highlighted chat.
    pub fn selected_chat(&self) -> Option<Chat> {
        self.selected.and_then(|ix| self.shown.get(ix)).map(|ix| self.chats[*ix].clone())
    }

    /// Whether the chats are still being read.
    pub fn is_loading(&self) -> bool {
        matches!(self.load, Load::Loading)
    }

    /// Open the highlighted chat (↵); while the chats are read, once they are.
    pub fn open_selected(&mut self, cx: &mut Context<Self>) {
        if self.is_loading() {
            self.open_when_loaded = true;
        } else if let Some(chat) = self.selected_chat() {
            cx.emit(ChatHistoryEvent::Open(chat));
        }
    }

    /// Move the highlight one row down (`down`) or up.
    pub fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        match self.selected {
            Some(ix) if !down => self.select(ix.saturating_sub(1), cx),
            Some(ix) => self.select(ix + 1, cx),
            None => self.select(0, cx),
        }
    }

    /// Read the chats again (and, with `roots`, the project's worktrees).
    fn reload(&mut self, roots: bool, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let read = cx.background_executor().spawn(async move {
            let chats = dove_agents::native::sessions().and_then(|store| store.chats(CHAT_LIMIT));
            let roots = roots.then(|| project_roots(&root));
            (chats, roots)
        });
        self._load = Some(cx.spawn(async move |this, cx| {
            let (chats, roots) = read.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(roots) = roots {
                    this.roots = roots;
                }
                match chats {
                    Ok(chats) => {
                        this.chats = chats.into_iter().map(Chat::new).collect();
                        this.load = Load::Loaded;
                    }
                    Err(error) => {
                        log::error!("reading the chat history failed: {error:#}");
                        this.load = Load::Failed(format!("Can't read the chats: {error:#}").into());
                    }
                }
                this.refilter(cx);
                if std::mem::take(&mut this.open_when_loaded) {
                    this.open_selected(cx);
                }
            });
        }));
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        let selected = self.selected.and_then(|ix| self.shown.get(ix)).map(|ix| self.chats[*ix].id.clone());
        self.shown = visible(&self.chats, &self.roots, self.all, &query);
        // The highlight stays on its chat while it is listed.
        self.selected = selected
            .and_then(|id| self.shown.iter().position(|ix| self.chats[*ix].id == id))
            .or_else(|| first_pick(&self.chats, &self.shown, self.current.as_ref()));
        self.scroll.scroll_to_item(self.selected.unwrap_or_default());
        cx.notify();
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        self.all = !self.all;
        self.refilter(cx);
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.shown.len() && self.selected != Some(ix) {
            self.selected = Some(ix);
            self.scroll.scroll_to_item(ix);
            cx.notify();
        }
    }

    fn move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            return;
        }
        cx.stop_propagation();
        self.step(false, cx);
    }

    fn move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            return;
        }
        cx.stop_propagation();
        self.step(true, cx);
    }

    fn confirm(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.renaming.is_some() {
            self.finish_rename(true, window, cx);
        } else {
            self.open_selected(cx);
        }
    }

    fn dismiss(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.renaming.is_some() {
            self.finish_rename(false, window, cx);
        } else {
            cx.emit(ChatHistoryEvent::Dismissed);
        }
    }

    fn start_rename(&mut self, chat: &Chat, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Chat title"));
        input.update(cx, |state, cx| {
            state.set_value(chat.title.to_string(), window, cx);
            state.focus(window, cx);
            state.select_all(window, cx);
        });
        self.renaming = Some(Renaming { id: chat.id.clone(), input });
        cx.notify();
    }

    /// End the rename: save the title (`save`) or drop it; focus goes back
    /// to the search field.
    fn finish_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Renaming { id, input }) = self.renaming.take() else { return };
        self.focus_search(window, cx);
        cx.notify();
        let title = input.read(cx).value().trim().to_string();
        let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) else { return };
        if !save || title.is_empty() || *chat.title == *title {
            return;
        }
        chat.title = clip(&title, TITLE_MAX);
        let title = chat.title.clone();
        cx.emit(ChatHistoryEvent::Renamed { id: id.clone(), title: title.clone() });
        let save = cx
            .background_executor()
            .spawn(async move { dove_agents::native::sessions().and_then(|store| store.set_title(&id, &title, false)) });
        self._load = Some(cx.spawn(async move |this, cx| {
            if let Err(error) = save.await {
                log::error!("renaming the chat failed: {error:#}");
            }
            let _ = this.update(cx, |this, cx| this.reload(false, cx));
        }));
    }

    /// Ask, then delete `chat`.
    fn confirm_delete(&mut self, chat: &Chat, window: &mut Window, cx: &mut Context<Self>) {
        let answer = Confirm::new("Delete this chat?")
            .detail(format!("“{}” and its transcript are removed from dove. This can't be undone.", chat.title))
            .danger("Delete")
            .cancel("Cancel")
            .ask(window, cx);
        let id = chat.id.clone();
        self.confirming = true;
        let this = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let answer = answer.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.confirming = false;
                    this.focus_search(window, cx);
                    if let Some(0) = answer {
                        this.delete(id, cx);
                    }
                });
            })
            .detach();
    }

    fn delete(&mut self, id: Arc<str>, cx: &mut Context<Self>) {
        cx.emit(ChatHistoryEvent::Deleting(id.clone()));
        remove_chat(&mut self.chats, &mut self.shown, &mut self.selected, &id);
        if self.current.as_ref() == Some(&id) {
            self.current = None;
        }
        self.refilter(cx);
        let delete = cx.background_executor().spawn(async move { dove_agents::native::sessions().and_then(|store| store.delete(&id)) });
        self._load = Some(cx.spawn(async move |this, cx| {
            if let Err(error) = delete.await {
                log::error!("deleting the chat failed: {error:#}");
            }
            let _ = this.update(cx, |this, cx| this.reload(false, cx));
        }));
    }

    fn render_switch(&self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let on = ease(ease_id("chat-history-all", cx.entity_id().as_u64()), if self.all { 1. } else { 0. }, SELECT_EASE, window, cx);
        h_flex()
            .id("chat-history-all")
            .flex_none()
            .gap(px(6.))
            .px(px(6.))
            .py(px(3.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_all(cx)))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(24.))
                    .h(px(14.))
                    .rounded(px(7.))
                    .bg(mix(t.border_strong, t.accent, on))
                    .child(div().absolute().top(px(2.)).left(px(2. + 10. * on)).size(px(10.)).rounded_full().bg(t.on_primary)),
            )
            .child(div().text_size(px(11.5)).text_color(t.text_secondary).child("All projects"))
    }

    fn render_row(&self, ix: usize, chat: &Chat, now: i64, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected == Some(ix);
        let current = self.current.as_ref() == Some(&chat.id);
        let mut meta: Vec<String> = Vec::with_capacity(3);
        if let Some(model) = &chat.model {
            meta.push(model.to_string());
        }
        meta.push(messages_label(chat.messages));
        // Another project's chat says where it ran: its folder's name (the
        // whole path wouldn't fit the row).
        if self.all && !in_project(&chat.cwd, &self.roots) {
            meta.push(match chat.cwd.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => home_relative(&chat.cwd).to_string(),
            });
        }
        let renaming = self.renaming.as_ref().filter(|renaming| renaming.id == chat.id);
        let title: AnyElement = match renaming {
            Some(renaming) => div()
                .h(px(22.))
                .px(px(6.))
                .rounded(px(5.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.accent_border)
                .child(Input::new(&renaming.input).appearance(false).px_0().py_0().text_size(px(13.)))
                .into_any_element(),
            None => div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(13.))
                .text_color(t.text)
                .child(chat.title.clone())
                .into_any_element(),
        };
        let action = |id: &'static str, icon: IconName, tip: &'static str| {
            div()
                .id((id, ix))
                .flex_none()
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|style| style.bg(t.hover_bg))
                .child(Icon::new(icon).size(px(14.)).text_color(t.text_muted))
                .managed_tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        };
        let rename_chat = chat.clone();
        let delete_chat = chat.clone();
        let open_chat = chat.clone();
        h_flex()
            .id(("chat-row", ix))
            .w_full()
            .h(px(ROW_H))
            .flex_none()
            .px(px(10.))
            .gap(px(10.))
            .rounded(px(8.))
            .when(selected, |this| this.bg(t.hover_bg))
            .hover(|style| style.bg(t.hover_bg))
            .cursor_pointer()
            .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| this.select(ix, cx)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if this.renaming.is_none() {
                    cx.emit(ChatHistoryEvent::Open(open_chat.clone()));
                }
            }))
            .child(
                v_flex().flex_1().min_w_0().gap(px(3.)).child(title).child(
                    h_flex()
                        .min_w_0()
                        .gap(px(6.))
                        .when(current, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .px(px(5.))
                                    .rounded(px(10.))
                                    .bg(t.accent_tint)
                                    .text_size(px(10.))
                                    .text_color(t.accent)
                                    .child("open here"),
                            )
                        })
                        .when_some(chat.source.clone(), |this, badge| {
                            this.child(
                                div()
                                    .flex_none()
                                    .px(px(5.))
                                    .rounded(px(10.))
                                    .bg(t.surface_active)
                                    .text_size(px(10.))
                                    .text_color(t.text_secondary)
                                    .child(badge),
                            )
                        })
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(meta.join(" · ")),
                        ),
                ),
            )
            .child(if selected {
                h_flex()
                    .flex_none()
                    .gap(px(2.))
                    .child(action("chat-rename", IconName::Pencil, "Rename").on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.start_rename(&rename_chat, window, cx);
                        },
                    )))
                    .child(action("chat-delete", IconName::Trash, "Delete").on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.confirm_delete(&delete_chat, window, cx);
                        },
                    )))
                    .into_any_element()
            } else {
                div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(when(chat.updated_at, now)).into_any_element()
            })
            .into_any_element()
    }

    fn render_list(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let note = |text: SharedString| {
            div().w_full().py(px(18.)).text_center().text_size(t.row_size).text_color(t.text_muted).child(text).into_any_element()
        };
        match &self.load {
            Load::Loading => return note("Reading the chats…".into()),
            Load::Failed(error) => return note(error.clone()),
            Load::Loaded => {}
        }
        if self.shown.is_empty() {
            let query = self.search.read(cx).value();
            let text = if !query.trim().is_empty() {
                format!("No chat matches “{}”", query.trim())
            } else if self.all {
                "No chats yet".to_string()
            } else {
                format!("No chats in {} yet", self.project)
            };
            return note(text.into());
        }
        let now = now_ms();
        let rows: Vec<AnyElement> =
            self.shown.iter().enumerate().map(|(ix, chat)| self.render_row(ix, &self.chats[*chat], now, t, cx)).collect();
        v_flex()
            .id("chat-history-list")
            .flex_1()
            .min_h_0()
            .gap(px(1.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(rows)
            .into_any_element()
    }
}

impl Render for ChatHistory {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let total = motion::duration(OPEN_EASE, cx);
        let shown = if total.is_zero() { 1. } else { (self.opened.elapsed().as_secs_f32() / total.as_secs_f32()).min(1.) };
        if shown < 1. {
            window.request_animation_frame();
        }
        let eased = 1. - (1. - shown).powi(3);
        let scope: SharedString = if self.all { "All projects".into() } else { self.project.clone() };
        let header = h_flex()
            .w_full()
            .flex_none()
            .gap(px(8.))
            .px(px(6.))
            .child(Icon::new(IconName::MessagesSquare).size(px(15.)).text_color(t.text_muted))
            .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Chat history"))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(scope),
            )
            .child(div().flex_1())
            .child(self.render_switch(&t, window, cx))
            .child(
                div()
                    .id("chat-history-import")
                    .flex_none()
                    .size(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|style| style.bg(t.hover_bg))
                    .child(Icon::new(IconName::ArrowDown).size(px(14.)).text_color(t.text_muted))
                    .managed_tooltip(|window, cx| Tooltip::new("Import sessions…").build(window, cx))
                    .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                        cx.emit(ChatHistoryEvent::Dismissed);
                        window.dispatch_action(Box::new(crate::actions::ImportSessions), cx);
                    })),
            )
            .child(
                div()
                    .id("chat-history-close")
                    .flex_none()
                    .size(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|style| style.bg(t.hover_bg))
                    .child(Icon::new(IconName::X).size(px(14.)).text_color(t.text_muted))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ChatHistoryEvent::Dismissed))),
            );
        let search = h_flex()
            .w_full()
            .h(px(SEARCH_H))
            .flex_none()
            .px(px(8.))
            .gap(px(8.))
            .rounded(px(9.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border)
            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
            .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(t.row_size)));
        let card = v_flex()
            .id(("chat-history", cx.entity_id().as_u64()))
            .relative()
            .top(px((1. - eased) * RISE))
            .opacity(eased)
            .w_full()
            .max_w(px(MAX_WIDTH))
            .max_h_full()
            .p(px(8.))
            .gap(px(8.))
            .rounded(t.radius_popover)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .occlude()
            .capture_action(cx.listener(Self::move_up))
            .capture_action(cx.listener(Self::move_down))
            .capture_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(Self::dismiss))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                // A click in the composer edits the `/resume` driving it.
                if this.renaming.is_none() && !this.confirming && !this.follows_composer {
                    cx.emit(ChatHistoryEvent::Dismissed);
                }
            }))
            .child(header)
            .child(search)
            .child(self.render_list(&t, cx));
        h_flex().absolute().top(px(10.)).bottom(px(10.)).left(px(16.)).right(px(16.)).justify_center().items_start().child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn chat(id: &str, cwd: &str, updated_at: i64, title: &str, model: Option<&str>) -> Chat {
        Chat::new(ChatSummary {
            session: dove_agent::SessionInfo {
                id: id.into(),
                cwd: PathBuf::from(cwd),
                title: Some(title.into()),
                title_auto: true,
                created_at: 0,
                updated_at,
                leaf: None,
                parent_session: None,
            },
            messages: 2,
            model: model.map(Into::into),
            first_prompt: None,
            source: None,
        })
    }

    #[test]
    fn a_project_holds_its_folder_its_subfolders_and_its_worktrees() {
        let roots = [PathBuf::from("C:/code/dove"), PathBuf::from("C:/code/dove-history")];
        assert!(in_project(Path::new("C:/code/dove"), &roots));
        assert!(in_project(Path::new("C:/code/dove/crates/dove"), &roots));
        assert!(in_project(Path::new("C:/code/dove-history"), &roots), "another worktree of the repository");
        assert!(in_project(Path::new("C:/code/dove/"), &roots), "a trailing separator");
        assert!(!in_project(Path::new("C:/code/dove-other"), &roots), "a sibling that only starts the same");
        assert!(!in_project(Path::new("C:/code"), &roots));
        if dove_os::paths::DRIVES {
            assert!(in_project(Path::new(r"c:\Code\Dove\src"), &roots), "Windows folders ignore case and slashes");
        }
    }

    #[test]
    fn the_list_is_the_projects_chats_newest_first_filtered_by_every_word() {
        let roots = [PathBuf::from("/work/a")];
        let chats = [
            chat("1", "/work/a", 100, "Fix the gutter", Some("anthropic/claude-opus-5-5")),
            chat("2", "/work/b", 300, "Discord bot", Some("openai/gpt-5")),
            chat("3", "/work/a/sub", 200, "Gutter colours", None),
            chat("4", "/work/a", 50, "Unrelated", None),
        ];
        assert_eq!(visible(&chats, &roots, false, ""), [2, 0, 3], "this project's, newest first");
        assert_eq!(visible(&chats, &roots, true, ""), [1, 2, 0, 3], "every project's with the toggle");
        assert_eq!(visible(&chats, &roots, false, "GUTTER"), [2, 0], "any case");
        assert_eq!(visible(&chats, &roots, false, "gutter opus"), [0], "every word, the model's too");
        assert_eq!(visible(&chats, &roots, true, "work/b"), [1], "the folder");
        assert!(visible(&chats, &roots, false, "discord").is_empty(), "another project's needs the toggle");
    }

    #[test]
    fn the_highlight_starts_on_the_newest_chat_the_block_doesnt_show() {
        // `/resume` and ↵ in a block showing the newest chat opens the one
        // before it, not the one already there.
        let roots = [PathBuf::from("/work/a")];
        let chats = [chat("old", "/work/a", 100, "Apples", None), chat("new", "/work/a", 200, "Pears", None)];
        let shown = visible(&chats, &roots, false, "");
        assert_eq!(shown, [1, 0]);
        let current: Arc<str> = "new".into();
        assert_eq!(first_pick(&chats, &shown, Some(&current)), Some(1), "Apples");
        assert_eq!(first_pick(&chats, &shown, None), Some(0), "an empty block: the newest");
        let only = visible(&chats[1..], &roots, false, "");
        assert_eq!(first_pick(&chats[1..], &only, Some(&current)), Some(0), "only the block's own");
        assert_eq!(first_pick(&chats, &[], Some(&current)), None);
    }

    #[test]
    fn deleting_a_highlighted_chat_moves_the_highlight_to_its_neighbour() {
        let roots = [PathBuf::from("/work/a")];
        let all = || vec![chat("a", "/work/a", 300, "A", None), chat("b", "/work/a", 200, "B", None), chat("c", "/work/a", 100, "C", None)];
        let picked = |chats: &[Chat], shown: &[usize], sel: Option<usize>| sel.map(|row| chats[shown[row]].id.to_string());
        for (sel, gone, want) in [(2, "c", Some("b")), (0, "a", Some("b")), (1, "b", Some("c")), (0, "c", Some("a")), (2, "a", Some("c"))] {
            let mut chats = all();
            let mut shown = visible(&chats, &roots, false, "");
            let mut selected = Some(sel);
            remove_chat(&mut chats, &mut shown, &mut selected, gone);
            assert_eq!(shown, visible(&chats, &roots, false, ""), "deleting {gone}");
            assert_eq!(picked(&chats, &shown, selected).as_deref(), want, "deleting {gone} with row {sel} highlighted");
        }
        let mut chats = vec![chat("only", "/work/a", 1, "Only", None)];
        let (mut shown, mut selected) = (vec![0], Some(0));
        remove_chat(&mut chats, &mut shown, &mut selected, "only");
        assert!(chats.is_empty() && shown.is_empty());
        assert_eq!(selected, None);
    }

    #[test]
    fn titles_fall_back_to_the_first_prompt_and_models_read_short() {
        let mut summary = ChatSummary {
            session: dove_agent::SessionInfo {
                id: "s".into(),
                cwd: PathBuf::from("/w"),
                title: None,
                title_auto: true,
                created_at: 0,
                updated_at: 0,
                leaf: None,
                parent_session: None,
            },
            messages: 3,
            model: Some("anthropic/claude-opus-5-5".into()),
            first_prompt: Some("\n  set up the bot\nwith slash commands".into()),
            source: None,
        };
        let chat = Chat::new(summary.clone());
        assert_eq!(chat.title.as_ref(), "set up the bot");
        assert_eq!(chat.model.as_deref(), Some("opus-5-5"));
        summary.first_prompt = None;
        assert_eq!(Chat::new(summary).title.as_ref(), "Untitled chat");
    }

    #[test]
    fn activity_reads_as_an_age_then_a_date() {
        let now = 1_800_000_000_000;
        let minute = 60_000;
        assert_eq!(when(now - 20_000, now), "just now");
        assert_eq!(when(now - 12 * minute, now), "12m ago");
        assert_eq!(when(now - 3 * 60 * minute, now), "3h ago");
        assert_eq!(when(now - 30 * 60 * minute, now), "yesterday");
        assert_eq!(when(now - 4 * 1440 * minute, now), "4d ago");
        assert!(when(now - 40 * 1440 * minute, now).chars().any(|c| c.is_ascii_digit()), "a date");
        assert_eq!(messages_label(1), "1 message");
        assert_eq!(messages_label(12), "12 messages");
    }
}
