//! The editor's right-click menus ("Editor menus · every submenu"): in the
//! code, on a selection, on an agent's change and on the line numbers, with
//! their Peek, Refactor, Give to an agent, Copy as and Git submenus. Each
//! row does what it says: the language server's moves and refactors, the
//! agents (through [`FilePanel::send_to_agents`]), git for the change under
//! the cursor, the debugger's breakpoints.
//!
//! What a menu needs from slow sources (the server's refactors, git blame,
//! the GitHub remote) is read first, off the UI thread, and the menu opens
//! with it.

use std::{path::PathBuf, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{self, RopeExt as _};
use gpui_kit::*;

use super::{Ask, FilePanel};
use crate::{
    actions::{FindReferences, FormatDocument, RenameSymbol},
    kit::{Menu, MenuEvent, MenuItem},
    lsp::{self, Goto},
    panes::{agents_panel, debug as debugger},
    project::NoticeLevel,
    theme::tokens,
    workspace::notify,
};

/// The longest a menu waits for the server's refactors and git.
const PREFETCH: Duration = Duration::from_millis(400);

/// The key contexts of the focused editor, for the keys its menus print.
const EDITOR: &[&str] = &[crate::actions::FILE_CONTEXT, "Input"];

/// What a line's last commit says, for the Git submenu's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Blame {
    /// "you" or the author's name.
    pub author: String,
    /// "2 days ago".
    pub when: String,
    pub summary: String,
}

/// `git blame --porcelain` of one line: its author, when and summary;
/// `you` is the repository's user name. `None` for a line not committed.
pub(crate) fn parse_blame(porcelain: &str, you: Option<&str>, now: u64) -> Option<Blame> {
    let mut author = None;
    let mut time = None;
    let mut summary = None;
    let mut commit = None;
    for line in porcelain.lines() {
        if commit.is_none() {
            commit = line.split_whitespace().next().map(str::to_string);
            continue;
        }
        if let Some(rest) = line.strip_prefix("author ") {
            author = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("author-time ") {
            time = rest.trim().parse::<u64>().ok();
        } else if let Some(rest) = line.strip_prefix("summary ") {
            summary = Some(rest.to_string());
        }
    }
    if commit.as_deref().is_some_and(|commit| commit.chars().all(|c| c == '0')) {
        return None;
    }
    let author = author?;
    let author = if you.is_some_and(|you| you == author) { "you".to_string() } else { author };
    Some(Blame { author, when: ago(now.saturating_sub(time?)), summary: summary.unwrap_or_default() })
}

/// "now", "4 min ago", "3 hours ago", "2 days ago", "5 months ago".
pub(crate) fn ago(seconds: u64) -> String {
    let plural = |n: u64, unit: &str| if n == 1 { format!("1 {unit} ago") } else { format!("{n} {unit}s ago") };
    match seconds {
        0..60 => "now".to_string(),
        60..3_600 => format!("{} min ago", seconds / 60),
        3_600..86_400 => plural(seconds / 3_600, "hour"),
        86_400..2_592_000 => plural(seconds / 86_400, "day"),
        2_592_000..31_536_000 => plural(seconds / 2_592_000, "month"),
        _ => plural(seconds / 31_536_000, "year"),
    }
}

/// A GitHub web address for `relative` at `commit`, lines `first..=last`,
/// from the `origin` remote's url; `None` for a remote elsewhere.
pub(crate) fn github_link(remote: &str, commit: &str, relative: &str, first: u32, last: u32) -> Option<String> {
    let remote = remote.trim().trim_end_matches(".git");
    let repo = remote
        .strip_prefix("git@github.com:")
        .or_else(|| remote.strip_prefix("https://github.com/"))
        .or_else(|| remote.strip_prefix("ssh://git@github.com/"))?;
    let lines = if first == last { format!("L{first}") } else { format!("L{first}-L{last}") };
    // Each name percent-encoded: a `#`, `?`, `%` or space in it would end
    // or change the address.
    let mut path = String::with_capacity(relative.len());
    for byte in relative.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            path.push(char::from(byte));
        } else {
            path.push_str(&format!("%{byte:02X}"));
        }
    }
    Some(format!("https://github.com/{repo}/blob/{commit}/{path}#{lines}"))
}

/// The comment that starts a line in `language`.
pub(crate) fn line_comment(language: &str) -> Option<&'static str> {
    Some(match language {
        "rust" | "c" | "cpp" | "go" | "javascript" | "typescript" | "tsx" | "java" | "kotlin" | "swift" | "csharp" | "zig" | "dart"
        | "scala" | "json" => "//",
        "python" | "bash" | "toml" | "yaml" | "ruby" | "make" | "cmake" | "powershell" | "r" | "elixir" | "nix" => "#",
        "lua" | "sql" | "haskell" => "--",
        _ => return None,
    })
}

/// `lines` with a line comment put on each, at the smallest indent, or
/// taken off when every non-blank line already has one.
pub(crate) fn toggle_comments(lines: &[&str], prefix: &str) -> Vec<String> {
    let filled: Vec<&&str> = lines.iter().filter(|line| !line.trim().is_empty()).collect();
    let commented = !filled.is_empty() && filled.iter().all(|line| line.trim_start().starts_with(prefix));
    if commented {
        return lines
            .iter()
            .map(|line| {
                if line.trim().is_empty() {
                    return line.to_string();
                }
                let indent = line.len() - line.trim_start().len();
                let rest = &line[indent + prefix.len()..];
                format!("{}{}", &line[..indent], rest.strip_prefix(' ').unwrap_or(rest))
            })
            .collect();
    }
    // The leading whitespace every line shares, so lines indented with
    // different characters (a tab, a no-break space) are cut where they agree.
    let indent = filled.iter().fold(None::<&str>, |common, line| {
        let lead = &line[..line.len() - line.trim_start().len()];
        Some(match common {
            None => lead,
            Some(common) => {
                let shared = common
                    .char_indices()
                    .zip(lead.chars())
                    .find(|((_, a), b)| a != b)
                    .map_or(common.len().min(lead.len()), |((at, _), _)| at);
                &common[..shared]
            }
        })
    });
    let indent = indent.map_or(0, str::len);
    lines
        .iter()
        .map(|line| if line.trim().is_empty() { line.to_string() } else { format!("{}{prefix} {}", &line[..indent], &line[indent..]) })
        .collect()
}

/// What a right-click found before its menu opens.
#[derive(Default)]
struct Prefetched {
    refactors: Vec<dove_lsp::lsp_types::CodeAction>,
    blame: Option<Blame>,
    link: Option<String>,
}

impl FilePanel {
    /// Show `items` with their top left 2px right of and below the pointer
    /// at `position` (10402, 12128), `width` wide, `highlight`ed row first;
    /// the editor gets the keys back when it closes.
    pub(super) fn show_menu(
        &mut self,
        items: Vec<MenuItem>,
        position: Point<Pixels>,
        width: f32,
        highlight: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = position + point(px(2.), px(2.));
        self.menu_line = None;
        if let Some(card) = &self.hover_card {
            card.update(cx, |card, cx| card.hide(cx));
        }
        let menu = cx.new(|cx| {
            let menu = Menu::new(items, position, Anchor::TopLeft, window, cx).width(width);
            match highlight {
                Some(ix) => menu.highlight(ix),
                None => menu,
            }
        });
        // The selection stays lit while the menu has the keys (11325).
        let menu_focus = menu.focus_handle(cx);
        self.editor.update(cx, |editor, cx| editor.set_selection_focus(Some(menu_focus), cx));
        let subscription = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, window, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.menu = None;
                this.menu_line = None;
                if let Some(mark) = &this.menu_mark {
                    mark.set(Vec::new(), cx);
                }
                this.editor.update(cx, |editor, cx| {
                    editor.set_selection_focus(None, cx);
                    editor.focus(window, cx);
                });
                cx.notify();
            }
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    /// Light the symbol the open code menu (or peek) acts on: an 18px blue
    /// chip with radius 3 (10402's `spawn`, 16802's peeked `debounce`).
    pub(super) fn mark_menu_symbol(&mut self, cx: &mut Context<Self>) {
        let Some(range) = self.symbol_range_at_cursor(cx) else {
            return;
        };
        let editor = self.editor.clone();
        let mark = self
            .menu_mark
            .get_or_insert_with(|| editor.update(cx, |editor, cx| editor.create_range_decorations_collection(Vec::new(), cx)));
        let color = crate::theme::with_alpha(crate::theme::tokens(cx).blue, 0x38);
        let chip = input::RangeDecoration::new(range)
            .with_style(input::RangeDecorationStyle::Chip { height: px(18.), radius: px(3.) })
            .with_color(color);
        mark.set(vec![chip], cx);
    }

    /// A row's handler that calls `f` on this pane.
    fn on_pane(
        &self,
        f: impl Fn(&mut FilePanel, &mut Window, &mut Context<FilePanel>) + 'static,
        cx: &Context<Self>,
    ) -> impl Fn(&mut Window, &mut App) + 'static {
        let this = cx.weak_entity();
        move |window, cx| {
            let _ = this.update(cx, |this, cx| f(this, window, cx));
        }
    }

    /// The 1-based lines of the selection, else the cursor's line.
    fn menu_lines(&self, cx: &App) -> (u32, u32) {
        match self.selection_ref(cx).and_then(|code| code.lines) {
            Some(lines) => lines,
            None => {
                let line = self.editor.read(cx).cursor_position().line + 1;
                (line, line)
            }
        }
    }

    /// The right-click menu in the code: on an agent's change, on a
    /// selection, or anywhere else. The line numbers have their own.
    pub(super) fn open_context_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered {
            return;
        }
        let line = self.editor.read(cx).cursor_position().line as usize;
        let has_selection = !self.editor.read(cx).selected_range().is_empty();
        if !has_selection && let Some(ix) = self.agent_changes.at_line(line) {
            self.open_hunk_menu(ix, position, window, cx);
            return;
        }
        let prefetch = self.prefetch(true, cx);
        cx.spawn_in(window, async move |this, cx| {
            let found = prefetch.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let items = if has_selection { this.selection_items(&found, cx) } else { this.code_items(&found, cx) };
                this.show_menu(items, position, 280., None, window, cx);
                if !has_selection {
                    this.mark_menu_symbol(cx);
                }
            });
        })
        .detach();
    }

    /// Read the refactors at the cursor (when `refactors`), the cursor
    /// line's blame and its GitHub link, waiting at most [`PREFETCH`].
    fn prefetch(&self, refactors: bool, cx: &mut Context<Self>) -> Task<Prefetched> {
        let (rope, range) = {
            let editor = self.editor.read(cx);
            (editor.text().clone(), editor.selected_range())
        };
        let actions = match (&self.lsp, refactors) {
            (Some(lsp), true) => Some(lsp.code_actions(&rope, range.clone(), cx)),
            _ => None,
        };
        let (first, last) = self.menu_lines(cx);
        let root = self.deps.project.read(cx).git_root().map(|root| root.to_path_buf());
        let relative = self.deps.project.read(cx).git_relative(&self.path);
        let dirty = self.dirty;
        let git = cx.background_executor().spawn(async move {
            let (Some(root), Some(relative)) = (root, relative) else {
                return (None, None);
            };
            let git = |args: &[&str]| crate::panes::flow::run::git(&root, args).ok();
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
            let you = git(&["config", "user.name"]).map(|name| name.trim().to_string());
            // A buffer with unsaved edits has lines git can't place.
            let blame = (!dirty)
                .then(|| git(&["blame", "-L", &format!("{first},{first}"), "--porcelain", "--", &relative]))
                .flatten()
                .and_then(|porcelain| parse_blame(&porcelain, you.as_deref(), now));
            let link = git(&["remote", "get-url", "origin"])
                .zip(git(&["rev-parse", "HEAD"]))
                .and_then(|(remote, commit)| github_link(remote.lines().next().unwrap_or_default(), commit.trim(), &relative, first, last));
            (blame, link)
        });
        let timeout = cx.background_executor().timer(PREFETCH);
        cx.background_executor().spawn(async move {
            let actions = async {
                match actions {
                    Some(actions) => actions.await.unwrap_or_default(),
                    None => Vec::new(),
                }
            };
            let both = async { (actions.await, git.await) };
            let (actions, (blame, link)) = smol::future::or(async { Some(both.await) }, async {
                timeout.await;
                None
            })
            .await
            .unwrap_or_default();
            let refactors = actions
                .into_iter()
                .filter(|action| action.kind.as_ref().is_some_and(|kind| kind.as_str().starts_with("refactor")))
                .collect();
            Prefetched { refactors, blame, link }
        })
    }

    /// 10402: right-click in the code.
    fn code_items(&self, found: &Prefetched, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let symbol = self.symbol_at_cursor(cx);
        let about = |prefix: &str| match &symbol {
            Some(symbol) => format!("{prefix} {symbol}"),
            None => format!("{prefix} this line"),
        };
        let capabilities = self.editor.read(cx).context_menu_capabilities();
        let mut items = self.navigation_items(cx, true);
        items.extend([
            MenuItem::separator(),
            self.refactor_item(found, cx),
            MenuItem::new("Format Document")
                .kbd(crate::palette::keys_for(&FormatDocument, cx).unwrap_or_default())
                .disabled(!self.lsp.as_ref().is_some_and(|lsp| lsp.has_formatting(cx)))
                .on_select(|window, cx| window.dispatch_action(Box::new(FormatDocument), cx)),
            MenuItem::separator(),
            MenuItem::new(about("Ask AI about"))
                .ai()
                .kbd(crate::palette::keys_for(&crate::actions::AskAgentAboutSelection, cx).unwrap_or_default())
                .on_select(self.on_pane(|this, window, cx| this.send_to_agents(Ask::AboutCode, window, cx), cx)),
            MenuItem::new(about("Explain"))
                .ai()
                .on_select(self.on_pane(|this, window, cx| this.send_to_agents(Ask::Explain, window, cx), cx)),
            MenuItem::new(match &symbol {
                Some(symbol) => format!("Write tests for {symbol}"),
                None => "Write tests for this".to_string(),
            })
            .ai()
            .on_select(self.on_pane(|this, window, cx| this.send_to_agents(Ask::WriteTests, window, cx), cx)),
            self.give_item(cx),
            MenuItem::separator(),
        ]);
        items.extend(self.clipboard_items(capabilities.has_selection(), capabilities.is_editable(), found, cx));
        items.extend([MenuItem::separator(), self.git_item(found, cx), self.breakpoint_item(cx)]);
        items
    }

    /// 11325: right-click on a selection.
    fn selection_items(&self, found: &Prefetched, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let (first, last) = self.menu_lines(cx);
        let count = last - first + 1;
        let header = if count == 1 { "1 line selected".to_string() } else { format!("{count} lines selected") };
        let detail = if first == last { format!("{} {first}", self.name) } else { format!("{} {first}–{last}", self.name) };
        let capabilities = self.editor.read(cx).context_menu_capabilities();
        let comment = line_comment(crate::panes::language_for(&self.path)).is_some();
        let mut items = vec![
            MenuItem::header(header, Some(detail.into())),
            MenuItem::new("Ask AI about this")
                .ai()
                .kbd(crate::palette::keys_for(&crate::actions::AskAgentAboutSelection, cx).unwrap_or_default())
                .on_select(self.on_pane(|this, window, cx| this.send_to_agents(Ask::AboutCode, window, cx), cx)),
            MenuItem::new("Fix").ai().on_select(self.on_pane(|this, window, cx| this.send_to_agents(Ask::Fix, window, cx), cx)),
            MenuItem::new("Explain").ai().on_select(self.on_pane(|this, window, cx| this.send_to_agents(Ask::Explain, window, cx), cx)),
            MenuItem::new("Add to chat")
                .icon(IconName::Plus)
                .detail("as context")
                .kbd(crate::palette::keys_in(&super::AddToChat, EDITOR, cx).unwrap_or_default())
                .on_select(self.on_pane(|this, window, cx| this.send_to_agents(Ask::AddToChat, window, cx), cx)),
            self.give_item(cx),
            MenuItem::separator(),
        ];
        items.extend(self.clipboard_items(true, capabilities.is_editable(), found, cx));
        items.push(MenuItem::separator());
        items.extend(self.navigation_items(cx, false));
        items.extend([
            MenuItem::separator(),
            self.refactor_item(found, cx),
            MenuItem::new("Format Selection")
                .kbd(crate::palette::keys_for(&super::FormatSelection, cx).unwrap_or_default())
                .disabled(!self.lsp.as_ref().is_some_and(|lsp| lsp.has_range_formatting(cx)) || !capabilities.is_editable())
                .on_select(|window, cx| window.dispatch_action(Box::new(super::FormatSelection), cx)),
            MenuItem::new("Comment Lines")
                // Ctrl K Ctrl C: Ctrl / shows the keys.
                .kbd(crate::palette::keys_for(&super::ToggleLineComment, cx).unwrap_or_default())
                .disabled(!comment || !capabilities.is_editable())
                .on_select(self.on_pane(|this, window, cx| this.toggle_line_comments(window, cx), cx)),
            MenuItem::separator(),
            self.git_item(found, cx),
        ]);
        items
    }

    /// Go to Definition, Find All References, Peek, Rename and (in the
    /// code) Change All Occurrences.
    fn navigation_items(&self, cx: &mut Context<Self>, full: bool) -> Vec<MenuItem> {
        let capabilities = self.editor.read(cx).context_menu_capabilities();
        let has = |can: &dyn Fn(&lsp::LspDocument) -> bool| self.lsp.as_ref().is_some_and(|lsp| can(lsp));
        let references = has(&|lsp| lsp.has_references(cx));
        let rename = has(&|lsp| lsp.has_rename(cx));
        let mut items = vec![
            MenuItem::new("Go to Definition")
                .kbd(crate::palette::keys_in(&input::GoToDefinition, EDITOR, cx).unwrap_or_default())
                .disabled(!capabilities.has_definition())
                .on_select(|window, cx| window.dispatch_action(Box::new(input::GoToDefinition), cx)),
            MenuItem::new("Find All References")
                .kbd(crate::palette::keys_for(&FindReferences, cx).unwrap_or_default())
                .disabled(!references)
                .on_select(|window, cx| window.dispatch_action(Box::new(FindReferences), cx)),
        ];
        if full {
            items.push(MenuItem::new("Peek").submenu(self.peek_items(cx)).submenu_width(280.));
        }
        items.push(
            MenuItem::new("Rename Symbol")
                .kbd(crate::palette::keys_for(&RenameSymbol, cx).unwrap_or_default())
                .disabled(!rename)
                .on_select(|window, cx| window.dispatch_action(Box::new(RenameSymbol), cx)),
        );
        if full {
            items.push(
                MenuItem::new("Change All Occurrences")
                    .kbd(crate::palette::keys_in(&super::ChangeAllOccurrences, EDITOR, cx).unwrap_or_default())
                    .disabled(self.symbol_at_cursor(cx).is_none())
                    .on_select(self.on_pane(|this, _, cx| this.select_all_occurrences(cx), cx)),
            );
        }
        items
    }

    /// 12875's Peek.
    fn peek_items(&self, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let lsp = self.lsp.clone();
        let has = |goto: Option<Goto>| {
            lsp.as_ref().is_some_and(|lsp| match goto {
                Some(goto) => lsp.has_goto(goto, cx),
                None => lsp.has_references(cx),
            })
        };
        vec![
            MenuItem::new("Peek Definition")
                .kbd(crate::palette::keys_in(&super::PeekDefinition, EDITOR, cx).unwrap_or_default())
                .disabled(!self.editor.read(cx).context_menu_capabilities().has_definition())
                .on_select(self.on_pane(|this, window, cx| this.peek(super::peek::Peek::Definition, window, cx), cx)),
            MenuItem::new("Peek References")
                .kbd(crate::palette::keys_in(&super::PeekReferences, EDITOR, cx).unwrap_or_default())
                .disabled(!has(None))
                .on_select(self.on_pane(|this, window, cx| this.peek(super::peek::Peek::References, window, cx), cx)),
            MenuItem::new("Peek Type Definition")
                .disabled(!has(Some(Goto::TypeDefinition)))
                .on_select(self.on_pane(|this, window, cx| this.peek(super::peek::Peek::TypeDefinition, window, cx), cx)),
            MenuItem::new("Peek Implementations")
                .kbd(crate::palette::keys_in(&super::PeekImplementations, EDITOR, cx).unwrap_or_default())
                .disabled(!has(Some(Goto::Implementation)))
                .on_select(self.on_pane(|this, window, cx| this.peek(super::peek::Peek::Implementations, window, cx), cx)),
        ]
    }

    /// Refactor ›: the server's refactors at the cursor, and "Refactor with
    /// AI…" (the inline change prompt).
    fn refactor_item(&self, found: &Prefetched, cx: &mut Context<Self>) -> MenuItem {
        let mut items = Vec::new();
        if let Some(server) = self.lsp.as_ref().and_then(|lsp| lsp.server_name(cx)) {
            items.push(MenuItem::section(server.replace('-', " ")));
        }
        for action in &found.refactors {
            let disabled = action.disabled.is_some();
            let lsp = self.lsp.clone();
            let action = action.clone();
            let title = action.title.clone();
            items.push(MenuItem::new(title).disabled(disabled).on_select(move |window, cx| {
                let Some(lsp) = lsp.as_ref() else {
                    return;
                };
                let run = lsp.perform(action.clone(), cx);
                window
                    .spawn(cx, async move |cx| {
                        if let Err(err) = run.await {
                            let _ = cx.update(|window, cx| notify(window, cx, NoticeLevel::Error, lsp::error_text(&err)));
                        }
                    })
                    .detach();
            }));
        }
        if found.refactors.is_empty() {
            items.push(MenuItem::new("No refactors here").disabled(true));
        }
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new("Refactor with AI…")
                .ai()
                .detail("describe it")
                .on_select(self.on_pane(|this, window, cx| this.send_to_agents(Ask::AboutCode, window, cx), cx)),
        );
        MenuItem::new("Refactor").submenu(items)
    }

    /// Give to an agent ›: the agents of the current task (the one the
    /// agents panel shows, else the one changing this file), then a new task.
    fn give_item(&self, cx: &mut Context<Self>) -> MenuItem {
        let mut items = Vec::new();
        let current = agents_panel::shown_task(cx).map(|task| (task, false)).or_else(|| {
            let session = crate::tasks::agents_in_file(&self.path, cx).into_iter().next()?.session;
            Some((crate::tasks::summarize(&session, cx), true))
        });
        if let Some((task, open)) = current {
            items.push(MenuItem::section(format!("Agents in {}", task.title)));
            for agent in &task.agents {
                let state = if agent.working {
                    "after its current step"
                } else if agent.activity.starts_with("waits") {
                    "waiting"
                } else {
                    "free now"
                };
                let name: SharedString = agent.name.to_string().into();
                let session = task.session.clone();
                items.push(MenuItem::new(agent.role.label()).role(agent.role).detail(state).on_select(self.on_pane(
                    move |this, window, cx| {
                        // The message goes to the panel's open task.
                        if open {
                            agents_panel::open_task(session.clone(), window, cx);
                        }
                        this.send_to_agents(Ask::GiveTo(name.clone()), window, cx)
                    },
                    cx,
                )));
            }
            items.push(MenuItem::separator());
        }
        items.push(
            MenuItem::new("New task with this code…")
                .icon(IconName::Plus)
                .on_select(self.on_pane(|this, window, cx| this.send_to_agents(Ask::NewTask, window, cx), cx)),
        );
        MenuItem::new("Give to an agent").icon(IconName::Bot).submenu(items).submenu_width(270.)
    }

    /// Cut, Copy, Paste and Copy as ›.
    fn clipboard_items(&self, selection: bool, editable: bool, found: &Prefetched, cx: &mut Context<Self>) -> Vec<MenuItem> {
        vec![
            MenuItem::new("Cut")
                .kbd(crate::palette::keys_in(&input::Cut, EDITOR, cx).unwrap_or_default())
                .disabled(!(selection && editable))
                .on_select(|window, cx| window.dispatch_action(Box::new(input::Cut), cx)),
            MenuItem::new("Copy")
                .kbd(crate::palette::keys_in(&input::Copy, EDITOR, cx).unwrap_or_default())
                .disabled(!selection)
                .on_select(|window, cx| window.dispatch_action(Box::new(input::Copy), cx)),
            MenuItem::new("Paste")
                .kbd(crate::palette::keys_in(&input::Paste, EDITOR, cx).unwrap_or_default())
                .disabled(!editable)
                .on_select(|window, cx| window.dispatch_action(Box::new(input::Paste), cx)),
            MenuItem::new("Copy as").submenu(self.copy_as_items(found, cx)).submenu_width(300.),
        ]
    }

    /// 12875's Copy as: every way to share where this code is.
    fn copy_as_items(&self, found: &Prefetched, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let (first, last) = self.menu_lines(cx);
        let relative = self.deps.project.read(cx).relative(&self.path).unwrap_or_else(|| self.path.to_string_lossy().into_owned());
        let lines = if first == last { first.to_string() } else { format!("{first}-{last}") };
        let path_and_line = format!("{relative}:{lines}");
        let short = format!(".../{}:{lines}", self.name);
        let anchor = if first == last { format!("L{first}") } else { format!("L{first}-L{last}") };
        let markdown = format!("[{}:{lines}]({relative}#{anchor})", self.name);
        let code = self.code_block(first, last, &path_and_line, cx);
        let copy = |text: String| move |_: &mut Window, cx: &mut App| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        let mut items = vec![
            MenuItem::new("Path").detail(relative.clone()).on_select(copy(relative)),
            MenuItem::new("Path and line").detail(short).on_select(copy(path_and_line)),
            MenuItem::new("Markdown link").on_select(copy(markdown)),
        ];
        items.push(match found.link.clone() {
            Some(link) => MenuItem::new("GitHub link").detail("at this commit").on_select(copy(link)),
            None => MenuItem::new("GitHub link").detail("no GitHub remote").disabled(true),
        });
        items.push(MenuItem::separator());
        items.push(MenuItem::new("Code block with path").icon(IconName::Copy).on_select(copy(code)));
        items
    }

    /// Lines `first..=last` as a fenced block under their path, ready to
    /// paste into any AI chat.
    fn code_block(&self, first: u32, last: u32, place: &str, cx: &App) -> String {
        let rope = self.editor.read(cx).text();
        let lines = rope.lines_len();
        let start = rope.line_start_offset((first as usize).saturating_sub(1).min(lines.saturating_sub(1)));
        let end = rope.line_end_offset((last as usize).saturating_sub(1).min(lines.saturating_sub(1)));
        let code = rope.slice(start..end).to_string();
        format!("`{place}`\n```{}\n{code}\n```\n", crate::panes::language_for(&self.path))
    }

    /// 12875's Git: the change under the cursor, the line's last commit.
    fn git_item(&self, found: &Prefetched, cx: &mut Context<Self>) -> MenuItem {
        let line = self.editor.read(cx).cursor_position().line as usize;
        let on_change = self.hunks.iter().any(|hunk| {
            let end = hunk.start + hunk.lines.max(1);
            (hunk.start..end).contains(&line)
        });
        let tracked = self.tracked;
        let mut items = vec![
            MenuItem::new("Stage this change")
                .disabled(!on_change || self.dirty)
                .on_select(self.on_pane(|this, window, cx| this.act_on_git_change(crate::changes::Act::Stage, window, cx), cx)),
            MenuItem::new("Revert this change")
                .disabled(!on_change || self.dirty)
                .on_select(self.on_pane(|this, window, cx| this.act_on_git_change(crate::changes::Act::Discard, window, cx), cx)),
            MenuItem::separator(),
        ];
        if let Some(blame) = &found.blame {
            items.push(MenuItem::header(format!("{} · {}", blame.author, blame.when), Some(blame.summary.clone().into())));
        }
        let path = self.path.clone();
        let history_line = line;
        let line = line as u32 + 1;
        items.push(
            MenuItem::new("Show line history")
                .disabled(!tracked)
                .on_select(self.on_pane(move |this, _, cx| this.open_line_history(history_line, cx), cx)),
        );
        items.push(
            MenuItem::new("Open in Changes")
                .kbd(crate::palette::keys_for(&crate::actions::ShowChangesView, cx).unwrap_or_default())
                .on_select(move |window, cx| crate::pages::changes::reveal_file(&path, Some(line), window, cx)),
        );
        MenuItem::new("Git").submenu(items).submenu_width(300.)
    }

    /// Add or remove the breakpoint on the cursor's line.
    fn breakpoint_item(&self, cx: &mut Context<Self>) -> MenuItem {
        let line = self.editor.read(cx).cursor_position().line + 1;
        let label = if self.has_breakpoint(line, cx) { "Remove Breakpoint" } else { "Add Breakpoint" };
        MenuItem::new(label).kbd("F9").on_select(|window, cx| window.dispatch_action(Box::new(debugger::ToggleBreakpoint), cx))
    }

    fn has_breakpoint(&self, line: u32, cx: &mut App) -> bool {
        let key = debugger::model::path_key(&self.path);
        debugger::store(cx).read(cx).breakpoints().iter().any(|spec| spec.line == line && debugger::model::path_key(&spec.path) == key)
    }

    /// 12128: right-click on an agent's change.
    pub(super) fn open_hunk_menu(&mut self, ix: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hunk) = self.agent_changes.hunks().get(ix).cloned() else {
            return;
        };
        let role = hunk.role.label();
        let lines = hunk.changed_lines();
        let detail = format!("{lines} {} · {}", if lines == 1 { "line" } else { "lines" }, self.name);
        let files = self.agent_file_count(ix, cx);
        let session = hunk.session.clone();
        let set = hunk.set.clone();
        let file = hunk.file;
        let items = vec![
            MenuItem::role_header(hunk.role, format!("{role}'s change"), Some(detail.into())),
            MenuItem::new("Keep")
                .icon(IconName::Check)
                .positive()
                .kbd(crate::palette::keys_in(&crate::actions::KeepChanges, EDITOR, cx).unwrap_or_default())
                .on_select(self.on_pane(move |this, window, cx| this.keep_agent_hunk(ix, window, cx), cx)),
            // Lucide's history (a clock with a back arrow), as 12128 has it.
            MenuItem::new("Undo")
                .icon(IconName::RotateCcwClock)
                .on_select(self.on_pane(move |this, window, cx| this.undo_agent_hunk(ix, window, cx), cx)),
            MenuItem::new("Show before and after")
                .icon(IconName::Columns2)
                .on_select(move |window, cx| crate::pages::changes::show_agent_change(set.clone(), file, window, cx)),
            MenuItem::separator(),
            MenuItem::new(format!("Ask {role} why"))
                .ai()
                .on_select(self.on_pane(move |this, window, cx| this.send_to_agents(Ask::WhyAgent(ix), window, cx), cx)),
            MenuItem::new(format!("Open {role}'s chat"))
                .icon(IconName::ExternalLink)
                .on_select(move |window, cx| agents_panel::open_task(session.clone(), window, cx)),
            MenuItem::separator(),
            MenuItem::new(format!("Keep all of {role}'s changes"))
                .detail(if files == 1 { "1 file".to_string() } else { format!("{files} files") })
                .on_select(self.on_pane(move |this, window, cx| this.settle_agent(ix, true, window, cx), cx)),
            MenuItem::new(format!("Undo all of {role}'s changes"))
                .on_select(self.on_pane(move |this, window, cx| this.settle_agent(ix, false, window, cx), cx)),
            MenuItem::separator(),
            // The selection, else the change's own lines.
            MenuItem::new("Copy").kbd(crate::palette::keys_in(&input::Copy, EDITOR, cx).unwrap_or_default()).on_select(self.on_pane(
                move |this, window, cx| {
                    if this.editor.read(cx).selected_range().is_empty() {
                        let text = this.lines_text(&hunk.placed.lines, cx);
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    } else {
                        window.dispatch_action(Box::new(input::Copy), cx);
                    }
                },
                cx,
            )),
            MenuItem::new("Go to Definition")
                .kbd("F12")
                .disabled(!self.editor.read(cx).context_menu_capabilities().has_definition())
                .on_select(|window, cx| window.dispatch_action(Box::new(input::GoToDefinition), cx)),
        ];
        // Keep, the row Enter takes.
        self.show_menu(items, position, 290., Some(1), window, cx);
    }

    /// Buffer lines `lines` (0-based, end excluded) as text.
    fn lines_text(&self, lines: &std::ops::Range<usize>, cx: &App) -> String {
        let rope = self.editor.read(cx).text();
        let count = rope.lines_len();
        if lines.is_empty() || lines.start >= count {
            return String::new();
        }
        let start = rope.line_start_offset(lines.start);
        let end = rope.line_end_offset((lines.end - 1).min(count - 1));
        rope.slice(start..end).to_string()
    }

    /// 16802's line-number menu for 0-based `line`.
    pub(super) fn open_line_menu(&mut self, line: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered {
            return;
        }
        let point = input::Position::new(line as u32, 0);
        self.editor.update(cx, |editor, cx| editor.set_cursor_position(point, window, cx));
        let prefetch = self.prefetch(false, cx);
        cx.spawn_in(window, async move |this, cx| {
            let found = prefetch.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let items = this.line_items(line, position, &found, cx);
                // 16802's line-number menu is 290 wide, Add breakpoint lit.
                this.show_menu(items, position, 290., Some(0), window, cx);
                this.menu_line = Some(line);
            });
        })
        .detach();
    }

    /// The breakpoint lane's dot on the line whose number menu is open
    /// (16802: 10px red, 6px from the gutter's left, on the row's centre).
    pub(super) fn render_menu_line_dot(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let line = self.menu_line.filter(|_| self.menu.is_some())?;
        let editor = self.editor.read(cx);
        if !editor.visible_row_range().is_some_and(|rows| rows.contains(&line)) {
            return None;
        }
        let start = editor.text().line_start_offset(line);
        let row = editor.range_to_bounds(&(start..start))?;
        let pane = self.bounds.get();
        let top = row.top() - pane.top() + (row.size.height - px(10.)) / 2.;
        Some(div().absolute().left(px(6.)).top(top).size(px(10.)).rounded_full().bg(tokens(cx).red).into_any_element())
    }

    fn line_items(&self, line: usize, position: Point<Pixels>, found: &Prefetched, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let number = line as u32 + 1;
        let label = if self.has_breakpoint(number, cx) { "Remove breakpoint" } else { "Add breakpoint" };
        let field = |field: debugger::model::BreakpointField| {
            self.on_pane(
                move |this, window, cx| {
                    let host = cx.weak_entity().into();
                    this.debug.edit_breakpoint(&this.path.clone(), number, field, position, host, window, cx);
                    cx.notify();
                },
                cx,
            )
        };
        let mut items = vec![
            MenuItem::new(label).kbd("F9").on_select(|window, cx| window.dispatch_action(Box::new(debugger::ToggleBreakpoint), cx)),
            MenuItem::new("Add conditional breakpoint…").on_select(field(debugger::model::BreakpointField::Condition)),
            MenuItem::new("Add logpoint…").on_select(field(debugger::model::BreakpointField::LogMessage)),
            MenuItem::separator(),
        ];
        if let Some(ix) = self.agent_changes.at_line(line) {
            let hunk = &self.agent_changes.hunks()[ix];
            items.push(MenuItem::role_header(hunk.role, format!("{} · {}", hunk.role.label(), hunk.ago(cx)), Some("not kept yet".into())));
        } else if let Some(blame) = &found.blame {
            items.push(MenuItem::header(format!("{} · {}", blame.author, blame.when), Some(blame.summary.clone().into())));
        }
        let link = found.link.clone();
        items.extend([
            MenuItem::new("Show line history")
                .disabled(!self.tracked)
                .on_select(self.on_pane(move |this, _, cx| this.open_line_history(line, cx), cx)),
            MenuItem::new("Copy link to line").disabled(link.is_none()).on_select(move |_, cx| {
                if let Some(link) = &link {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                }
            }),
            MenuItem::separator(),
            MenuItem::new("Fold").kbd(crate::palette::keys_in(&super::FoldHere, EDITOR, cx).unwrap_or_default()).on_select(self.on_pane(
                move |this, _, cx| {
                    this.editor.update(cx, |editor, cx| editor.toggle_fold_around(line, cx));
                },
                cx,
            )),
            MenuItem::new("Go to line…")
                .kbd(crate::palette::keys_for(&crate::actions::GoToLine, cx).unwrap_or_default())
                .on_select(|window, cx| window.dispatch_action(Box::new(crate::actions::GoToLine), cx)),
        ]);
        items
    }

    /// Ctrl F2: a cursor on every occurrence of the word at the cursor.
    pub(super) fn select_all_occurrences(&mut self, cx: &mut Context<Self>) {
        let Some(word) = self.symbol_at_cursor(cx) else {
            return;
        };
        let text = self.editor.read(cx).text().to_string();
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let ranges: Vec<std::ops::Range<usize>> = text
            .match_indices(word.as_ref())
            .map(|(at, found)| at..at + found.len())
            .filter(|range| !text[..range.start].ends_with(is_word) && !text[range.end..].starts_with(is_word))
            .collect();
        let Some((first, rest)) = ranges.split_first() else {
            return;
        };
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(first.clone(), cx);
            for range in rest {
                editor.add_selection(range.clone(), cx);
            }
        });
    }

    /// Ctrl D: select the word at the caret; each press after it adds the
    /// next occurrence of the selection as another cursor.
    pub(super) fn add_next_occurrence(&mut self, cx: &mut Context<Self>) {
        let (text, selections) = {
            let editor = self.editor.read(cx);
            (editor.text().to_string(), editor.selection_ranges())
        };
        match next_occurrence(&text, &selections) {
            Some(Occurrence::Word(word)) => self.editor.update(cx, |editor, cx| editor.set_selected_range(word, cx)),
            Some(Occurrence::Next(next)) => self.editor.update(cx, |editor, cx| editor.add_selection(next, cx)),
            None => {}
        }
    }

    /// Ctrl /: comment the selected lines, or uncomment them.
    pub(super) fn toggle_line_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prefix) = line_comment(crate::panes::language_for(&self.path)) else {
            return;
        };
        let (first, last) = self.menu_lines(cx);
        let rope = self.editor.read(cx).text().clone();
        let lines = rope.lines_len();
        let start = rope.line_start_offset((first as usize - 1).min(lines - 1));
        let end = rope.line_end_offset((last as usize - 1).min(lines - 1));
        let text = rope.slice(start..end).to_string();
        let old: Vec<&str> = text.split('\n').collect();
        let new = toggle_comments(&old, prefix).join("\n");
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(start..end, cx);
            editor.replace(new.clone(), window, cx);
            editor.set_selected_range(start..start + new.len(), cx);
        });
        self.on_edit(cx);
    }

    /// Stage or revert the git change under the cursor (the saved file
    /// against the index).
    fn act_on_git_change(&mut self, act: crate::changes::Act, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.deps.project.read(cx);
        let (Some(root), Some(relative)) = (project.git_root().map(|root| root.to_path_buf()), project.git_relative(&self.path)) else {
            return;
        };
        let line = self.editor.read(cx).cursor_position().line as usize;
        let path: PathBuf = self.path.clone();
        let job = cx.background_executor().spawn(async move {
            let index = crate::panes::flow::run::git(&root, &["show", &format!(":{relative}")]).unwrap_or_default();
            let worktree = std::fs::read_to_string(&path).map_err(|err| anyhow::anyhow!("{err}"))?.replace("\r\n", "\n");
            let diff = dove_diff::Diff::new(&index, &worktree, &dove_diff::DiffOptions::default());
            let block = diff
                .blocks()
                .iter()
                .find(|block| block.new.contains(&line) || (block.new.is_empty() && block.new.start == line))
                .ok_or_else(|| anyhow::anyhow!("there is no change on this line"))?;
            let part = crate::changes::Part { old: block.old.clone(), new: block.new.clone() };
            crate::changes::apply_working_part(&root, &relative, &index, &worktree, &part, act)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Err(err) => notify(window, cx, NoticeLevel::Error, format!("{err:#}")),
                Ok(()) => {
                    this.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                    if act == crate::changes::Act::Discard {
                        this.reload(window, cx);
                    }
                }
            });
        })
        .detach();
    }
}

/// What Ctrl D does next.
#[derive(Debug, PartialEq, Eq)]
enum Occurrence {
    /// A lone caret selects the word it is in.
    Word(std::ops::Range<usize>),
    /// The next occurrence of the selected text, as another cursor.
    Next(std::ops::Range<usize>),
}

/// As VS Code's Ctrl D: a lone caret selects its word; otherwise the first
/// occurrence of the active selection's text after the last selection,
/// wrapping to the top, that no cursor holds yet. A selection that is a
/// whole word matches whole words only.
fn next_occurrence(text: &str, selections: &[std::ops::Range<usize>]) -> Option<Occurrence> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let active = selections.first()?.clone();
    if active.is_empty() {
        if selections.len() > 1 {
            return None;
        }
        let before: usize = text[..active.start].chars().rev().take_while(|c| is_word(*c)).map(char::len_utf8).sum();
        let after: usize = text[active.end..].chars().take_while(|c| is_word(*c)).map(char::len_utf8).sum();
        return (before + after > 0).then_some(Occurrence::Word(active.start - before..active.end + after));
    }
    let needle = &text[active.clone()];
    let bounded = |range: &std::ops::Range<usize>| !text[..range.start].ends_with(is_word) && !text[range.end..].starts_with(is_word);
    let whole_word = needle.chars().all(is_word) && bounded(&active);
    let from = selections.iter().map(|range| range.end).max()?;
    let after = text[from..].match_indices(needle).map(|(at, _)| from + at);
    let before = text.match_indices(needle).map(|(at, _)| at).take_while(|at| *at < from);
    after
        .chain(before)
        .map(|at| at..at + needle.len())
        .filter(|range| !whole_word || bounded(range))
        .find(|range| !selections.iter().any(|held| held.start < range.end && range.start < held.end))
        .map(Occurrence::Next)
}

#[cfg(test)]
mod tests {
    use super::{Blame, Occurrence, ago, github_link, next_occurrence, parse_blame, toggle_comments};

    #[test]
    fn ctrl_d_selects_the_word_then_adds_the_next_occurrences() {
        let text = "let add = 1; adder(add); add";
        // One selection.
        let one = |text: &str, range: std::ops::Range<usize>| next_occurrence(text, std::slice::from_ref(&range));
        // A caret in `add` selects it.
        assert_eq!(one(text, 5..5), Some(Occurrence::Word(4..7)));
        // Then the next whole `add`, skipping `adder`.
        assert_eq!(one(text, 4..7), Some(Occurrence::Next(19..22)));
        assert_eq!(next_occurrence(text, &[4..7, 19..22]), Some(Occurrence::Next(25..28)));
        // From the last one it wraps to the top; every one held: nothing.
        assert_eq!(one(text, 25..28), Some(Occurrence::Next(4..7)));
        assert_eq!(next_occurrence(text, &[4..7, 19..22, 25..28]), None);
        // Part of a word matches inside words too.
        assert_eq!(one(text, 4..6), Some(Occurrence::Next(13..15)));
        // A caret just after a word takes that word; on no word, or with
        // several carets, nothing happens.
        assert_eq!(one(text, 3..3), Some(Occurrence::Word(0..3)));
        assert_eq!(one("a  b", 2..2), None);
        assert_eq!(next_occurrence(text, &[5..5, 20..20]), None);
    }

    #[test]
    fn blame_names_you_and_says_how_long_ago() {
        let porcelain =
            "a1b2c3d4 45 45 1\nauthor Sam Lee\nauthor-time 1000\nsummary Split gutter into its own crate\nfilename x.rs\n\tcode\n";
        let blame = parse_blame(porcelain, Some("Sam Lee"), 1000 + 2 * 86_400).unwrap();
        assert_eq!(blame, Blame { author: "you".into(), when: "2 days ago".into(), summary: "Split gutter into its own crate".into() });
        assert_eq!(parse_blame(porcelain, Some("Ana"), 1000).unwrap().author, "Sam Lee");
        let uncommitted = "0000000000000000000000000000000000000000 45 45 1\nauthor Not Committed Yet\nauthor-time 5\n";
        assert_eq!(parse_blame(uncommitted, None, 9), None);
    }

    #[test]
    fn ages_read_as_the_menus_print_them() {
        assert_eq!(ago(30), "now");
        assert_eq!(ago(4 * 60), "4 min ago");
        assert_eq!(ago(3_600), "1 hour ago");
        assert_eq!(ago(40 * 86_400), "1 month ago");
    }

    #[test]
    fn github_links_point_at_the_commit_and_lines() {
        assert_eq!(
            github_link("git@github.com:dove/dove.git", "abc", "crates/x.rs", 46, 48).as_deref(),
            Some("https://github.com/dove/dove/blob/abc/crates/x.rs#L46-L48")
        );
        assert_eq!(
            github_link("https://github.com/dove/dove", "abc", "x.rs", 3, 3).as_deref(),
            Some("https://github.com/dove/dove/blob/abc/x.rs#L3")
        );
        assert_eq!(github_link("https://gitlab.com/dove/dove.git", "abc", "x.rs", 1, 1), None);
    }

    #[test]
    fn comments_go_on_at_the_smallest_indent_and_come_off_again() {
        let lines = ["    loop {", "", "        edits.settled().await;", "    }"];
        let on = toggle_comments(&lines, "//");
        assert_eq!(on, ["    // loop {", "", "    //     edits.settled().await;", "    // }"]);
        let refs: Vec<&str> = on.iter().map(String::as_str).collect();
        assert_eq!(toggle_comments(&refs, "//"), lines);
    }

    #[test]
    fn comments_on_lines_indented_with_a_tab_and_a_no_break_space() {
        let lines = ["\tlet a = 1;", "\u{a0}let b = 2;"];
        let on = toggle_comments(&lines, "//");
        assert_eq!(on, ["// \tlet a = 1;", "// \u{a0}let b = 2;"]);
        let refs: Vec<&str> = on.iter().map(String::as_str).collect();
        assert_eq!(toggle_comments(&refs, "//"), lines);
    }

    #[test]
    fn a_github_link_encodes_the_names_in_its_path() {
        assert_eq!(
            github_link("https://github.com/dove/dove", "abc", "C#/My Program?%.cs", 5, 5).as_deref(),
            Some("https://github.com/dove/dove/blob/abc/C%23/My%20Program%3F%25.cs#L5")
        );
        assert_eq!(
            github_link("https://github.com/dove/dove", "abc", "docs/café.md", 1, 1).as_deref(),
            Some("https://github.com/dove/dove/blob/abc/docs/caf%C3%A9.md#L1")
        );
    }
}
