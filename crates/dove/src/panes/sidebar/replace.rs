//! Replace across files ("Dove IDE · Code view · find and replace across
//! files", "Find and replace"): what a replace changes, worked out line by
//! line before anything is written; the Replace preview drawn over the
//! code ("Replace preview  debounce → debounce_ms  15 changes in 3 files
//! Close  Replace all 15", each file's changed lines old on red and new on
//! green, Skip file, "waits for Worker" on a file an agent is changing);
//! the card that says what changed and what still waits, with Undo; and
//! the recent searches the query field's Down arrow brings back.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::PathBuf,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::{
    kit::{Btn, Control as _, Role, role_icon},
    panes::file_icon,
    theme::{Tokens, tokens, with_alpha},
};

/// One match to replace: where, on which (1-based) line, and with what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub line: u32,
    pub range: Range<usize>,
    pub with: String,
}

/// What the replace does to `text`: every match of `re` not on a `skip`ped
/// line, replaced by `with` (`$1`, `${name}` expanded when `expand`, as a
/// regular expression search does). With `picks` (Replace with AI) only
/// the lines it names change, each to the text it gives for its matches.
pub fn edits(text: &str, re: &Regex, with: &str, expand: bool, skip: &HashSet<u32>, picks: Option<&HashMap<u32, String>>) -> Vec<Edit> {
    let mut out = Vec::new();
    let mut line = 1u32;
    let mut at = 0usize;
    for caps in re.captures_iter(text) {
        let Some(found) = caps.get(0) else {
            continue;
        };
        if found.start() == found.end() {
            continue;
        }
        line += text[at..found.start()].bytes().filter(|byte| *byte == b'\n').count() as u32;
        at = found.start();
        if skip.contains(&line) {
            continue;
        }
        let with = match picks {
            Some(picks) => match picks.get(&line) {
                Some(with) => with.clone(),
                None => continue,
            },
            None if expand => {
                let mut expanded = String::new();
                caps.expand(with, &mut expanded);
                expanded
            }
            None => with.to_owned(),
        };
        out.push(Edit { line, range: found.range(), with });
    }
    out
}

/// The text of each of `lines` (1-based) in `text`, to tell later whether
/// they are still where they were.
pub fn line_texts(text: &str, lines: impl IntoIterator<Item = u32>) -> Vec<(u32, String)> {
    lines.into_iter().map(|line| (line, text.lines().nth(line.saturating_sub(1) as usize).unwrap_or_default().to_owned())).collect()
}

/// Whether every line of `anchors` still holds the same text in `text`.
pub fn lines_in_place(text: &str, anchors: &[(u32, String)]) -> bool {
    line_texts(text, anchors.iter().map(|(line, _)| *line)) == anchors
}

/// `text` with `edits` made (in order, not overlapping).
pub fn apply(text: &str, edits: &[Edit]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for edit in edits {
        out.push_str(&text[at..edit.range.start]);
        out.push_str(&edit.with);
        at = edit.range.end;
    }
    out.push_str(&text[at..]);
    out
}

/// One changed line as the preview shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineChange {
    /// 1-based.
    pub line: u32,
    pub old: String,
    pub new: String,
    /// Matches replaced on it.
    pub count: usize,
}

/// The lines `edits` change in `text`, before and after.
pub fn line_changes(text: &str, edits: &[Edit]) -> Vec<LineChange> {
    let mut changes: Vec<LineChange> = Vec::new();
    let mut ix = 0;
    while ix < edits.len() {
        let line = edits[ix].line;
        let start = text[..edits[ix].range.start].rfind('\n').map_or(0, |at| at + 1);
        let mut end = ix;
        while end < edits.len() && edits[end].line == line {
            end += 1;
        }
        let last = edits[end - 1].range.end;
        let stop = text[last..].find('\n').map_or(text.len(), |at| last + at);
        let old = &text[start..stop];
        let local: Vec<Edit> = edits[ix..end]
            .iter()
            .map(|edit| Edit { line, range: edit.range.start - start..edit.range.end - start, with: edit.with.clone() })
            .collect();
        changes.push(LineChange {
            line,
            old: old.strip_suffix('\r').unwrap_or(old).to_owned(),
            new: apply(old, &local).trim_end_matches('\r').to_owned(),
            count: end - ix,
        });
        ix = end;
    }
    changes
}

/// A regular expression that doesn't parse, as the field says it:
/// "Unclosed bracket after settled".
pub fn pattern_error(query: &str, error: &str) -> String {
    let what = error.lines().last().unwrap_or(error).trim().trim_start_matches("error:").trim();
    let said = match what {
        "unclosed group" => "Unclosed bracket".to_owned(),
        "unopened group" => "A ) with no ( before it".to_owned(),
        "unclosed character class" => "Unclosed [".to_owned(),
        "repetition operator missing expression" => "Nothing before the * + or ?".to_owned(),
        "incomplete escape sequence, reached end of pattern prematurely" => "A \\ at the end".to_owned(),
        other => {
            let mut chars = other.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_else(|| "Not a pattern".to_owned())
        }
    };
    // The caret line under the pattern marks where.
    let caret = error.lines().find(|line| line.trim_start().starts_with('^')).map(|line| line.find('^').unwrap_or(0));
    let pattern_line = error.lines().find(|line| line.trim() == query.trim()).or_else(|| error.lines().nth(1));
    let at = match (caret, pattern_line) {
        (Some(caret), Some(line)) => {
            let indent = line.len() - line.trim_start().len();
            Some(caret.saturating_sub(indent))
        }
        _ => None,
    };
    let before = at
        .and_then(|at| query.get(..at.min(query.len())))
        .map(|head| head.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).find(|word| !word.is_empty()).unwrap_or_default())
        .unwrap_or_default();
    if before.is_empty() { said } else { format!("{said} after {before}") }
}

/// A search the query field's Down arrow brings back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    /// "pattern" (.* was on) or "meaning"; empty for plain text.
    #[serde(default)]
    pub kind: String,
}

/// Recent searches kept.
const RECENT: usize = 8;

/// `recent` with `search` first, once.
pub fn remember(recent: &mut Vec<Recent>, search: Recent) {
    if search.query.trim().is_empty() {
        return;
    }
    recent.retain(|old| old.query != search.query || old.kind != search.kind);
    recent.insert(0, search);
    recent.truncate(RECENT);
}

fn recent_file() -> PathBuf {
    crate::settings::store::user_file().with_file_name("recent-searches.json")
}

pub fn load_recent() -> Vec<Recent> {
    std::fs::read(recent_file()).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

pub fn save_recent(recent: &[Recent]) {
    if let Ok(json) = serde_json::to_vec_pretty(recent) {
        let _ = std::fs::write(recent_file(), json);
    }
}

/// One file in the preview.
#[derive(Clone)]
pub struct PreviewFile {
    pub path: PathBuf,
    pub relative: String,
    pub changes: Vec<LineChange>,
    /// Matches in the file, skipped ones too.
    pub matches: usize,
    /// The agent changing it: it is replaced once the agent is done.
    pub waits: Option<Role>,
}

pub enum PreviewEvent {
    Close,
    ReplaceAll,
    SkipFile(PathBuf),
    Open(PathBuf, u32),
}

/// Changed lines a file shows before "6 more changes in gutter.rs".
const SHOWN: usize = 2;

/// The Replace preview over the code.
pub struct ReplacePreview {
    pub from: SharedString,
    pub to: SharedString,
    pub files: Vec<PreviewFile>,
    expanded: HashSet<PathBuf>,
    scroll: ScrollHandle,
}

impl EventEmitter<PreviewEvent> for ReplacePreview {}

impl ReplacePreview {
    pub fn new(from: SharedString, to: SharedString, files: Vec<PreviewFile>) -> Self {
        Self { from, to, files, expanded: HashSet::new(), scroll: ScrollHandle::new() }
    }

    pub fn set_files(&mut self, files: Vec<PreviewFile>, cx: &mut Context<Self>) {
        self.files = files;
        cx.notify();
    }

    pub fn changes(&self) -> usize {
        self.files.iter().flat_map(|file| &file.changes).map(|change| change.count).sum()
    }
}

impl Render for ReplacePreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let changes = self.changes();
        let files = self.files.iter().filter(|file| !file.changes.is_empty()).count();
        let mut body = v_flex().w_full();
        for file in &self.files {
            if file.changes.is_empty() {
                continue;
            }
            let name = file.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let dir = file.relative.rsplit_once('/').map(|(dir, _)| dir.to_owned()).unwrap_or_default();
            let replaced: usize = file.changes.iter().map(|change| change.count).sum();
            let count = if replaced == file.matches {
                format!("{replaced} {}", if replaced == 1 { "change" } else { "changes" })
            } else {
                format!("{replaced} of {} changes", file.matches)
            };
            let skip = file.path.clone();
            body =
                body.child(
                    h_flex()
                        .w_full()
                        .h(px(30.))
                        .pl(px(14.))
                        .pr(px(12.))
                        .gap(px(8.))
                        .bg(t.surface_step(0.035))
                        .border_t_1()
                        .border_color(t.border_subtle)
                        .child(file_icon(&file.path, t.text_muted, &t).size(px(14.)).flex_none())
                        .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name.clone()))
                        .child(div().flex_shrink(1.).min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(dir))
                        .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(count))
                        .child(div().flex_1())
                        .when_some(file.waits, |this, role| {
                            this.child(
                                h_flex().flex_none().gap(px(5.)).child(role_icon(role, 13., &t)).child(
                                    div().text_size(px(11.5)).text_color(role.color(&t)).child(format!("waits for {}", role.label())),
                                ),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("preview-skip-{}", file.relative)))
                                .control(accesskit::Role::Button, format!("Skip {name}"), &t)
                                .flex_none()
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .text_color(t.text_secondary)
                                .hover(|style| style.text_color(t.text))
                                .child("Skip file")
                                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PreviewEvent::SkipFile(skip.clone())))),
                        ),
                );
            let all = self.expanded.contains(&file.path);
            let shown = if all { file.changes.len() } else { file.changes.len().min(SHOWN) };
            for change in &file.changes[..shown] {
                let (path, line) = (file.path.clone(), change.line);
                body = body.child(
                    v_flex()
                        .id(SharedString::from(format!("preview-{}-{}", file.relative, change.line)))
                        .control(
                            accesskit::Role::Link,
                            format!("{name} line {}: {} becomes {}", change.line, change.old.trim(), change.new.trim()),
                            &t,
                        )
                        .w_full()
                        .cursor_pointer()
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(PreviewEvent::Open(path.clone(), line))))
                        .child(code_row(None, &change.old, false, &t))
                        .child(code_row(Some(change.line), &change.new, true, &t)),
                );
            }
            if shown < file.changes.len() {
                let more: usize = file.changes[shown..].iter().map(|change| change.count).sum();
                let path = file.path.clone();
                body = body.child(
                    h_flex().h(px(24.)).pl(px(57.)).child(
                        div()
                            .id(SharedString::from(format!("preview-more-{}", file.relative)))
                            .control(
                                accesskit::Role::Button,
                                format!("Show {more} more {} in {name}", if more == 1 { "change" } else { "changes" }),
                                &t,
                            )
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(t.blue)
                            .child(format!("{more} more {} in {name}", if more == 1 { "change" } else { "changes" }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.expanded.insert(path.clone());
                                cx.notify();
                            })),
                    ),
                );
            }
        }
        v_flex()
            .id("replace-preview")
            .role(accesskit::Role::Group)
            .aria_label("Replace preview")
            .size_full()
            .font_family(t.ui_font.clone())
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .h(px(40.))
                    .pl(px(14.))
                    .pr(px(12.))
                    .gap(px(10.))
                    .child(Icon::new(IconName::Replace).size(px(13.)).text_color(t.text_secondary).flex_none())
                    .child(
                        div().flex_none().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Replace preview"),
                    )
                    .child(
                        h_flex()
                            .flex_shrink(1.)
                            .min_w_0()
                            .gap(px(4.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .child(div().truncate().text_color(t.error_text).child(self.from.clone()))
                            .child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(t.text_muted).flex_none())
                            .child(div().truncate().text_color(t.added_ink).child(self.to.clone())),
                    )
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(format!(
                        "{changes} {} in {files} {}",
                        if changes == 1 { "change" } else { "changes" },
                        if files == 1 { "file" } else { "files" }
                    )))
                    .child(div().flex_1())
                    .child(Btn::new("preview-close", "Close").small().on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Close))))
                    .child(
                        Btn::new("preview-replace-all", format!("Replace all {changes}"))
                            .small()
                            .primary()
                            .disabled(changes == 0)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::ReplaceAll))),
                    ),
            )
            .child(div().id("replace-preview-body").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll).child(body))
    }
}

/// An old (red) or new (green, numbered) code line of the preview.
fn code_row(line: Option<u32>, text: &str, added: bool, t: &Tokens) -> Div {
    let hue = if added { t.green } else { t.red };
    h_flex()
        .w_full()
        .h(px(20.))
        .bg(with_alpha(hue, 0x1c))
        .child(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .w(px(44.))
                .pr(px(12.))
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .text_color(t.line_number)
                .children(line.map(|line| line.to_string())),
        )
        .child(div().flex_none().w(px(3.)).h_full().bg(hue))
        .child(div().flex_none().w(px(10.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .font_family(t.mono_font.clone())
                .text_size(px(12.5))
                .text_color(t.code_text)
                .child(SharedString::from(text.replace('\t', "    "))),
        )
}

pub enum AfterEvent {
    Undo,
}

/// "✓ Replaced 7 in settings.rs and watcher.rs · 8 in gutter.rs will be
/// replaced when Worker is done with it.  Undo".
pub struct AfterReplace {
    pub title: SharedString,
    pub waiting: Option<SharedString>,
}

impl EventEmitter<AfterEvent> for AfterReplace {}

impl Render for AfterReplace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        h_flex()
            .id("after-replace")
            .w(px(520.))
            .pt(px(10.))
            .pb(px(10.))
            .pl(px(14.))
            .pr(px(10.))
            .gap(px(10.))
            .rounded(px(10.))
            .bg(t.tooltip_bg)
            .border_1()
            .border_color(t.border_default)
            .shadow(vec![Tokens::drop_shadow(&t, 10., 28., 0x90)])
            .font_family(t.ui_font.clone())
            .occlude()
            .child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green).flex_none())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(self.title.clone()))
                    .children(
                        self.waiting
                            .clone()
                            .map(|waiting| div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(waiting)),
                    ),
            )
            .child(Btn::new("after-replace-undo", "Undo").small().on_click(cx.listener(|_, _, _, cx| cx.emit(AfterEvent::Undo))))
    }
}

/// What the Search tab shows over the code of a window's front file.
#[derive(Default)]
struct Shown {
    preview: Option<Entity<ReplacePreview>>,
    after: Option<Entity<AfterReplace>>,
    /// The Replace with AI card.
    card: Option<AnyView>,
}

#[derive(Default)]
struct Overlays(HashMap<EntityId, Shown>);

impl Global for Overlays {}

/// Show `preview` (or none) over the front file of `workspace`.
pub fn show_preview(workspace: EntityId, preview: Option<Entity<ReplacePreview>>, cx: &mut App) {
    cx.default_global::<Overlays>().0.entry(workspace).or_default().preview = preview;
}

/// Show the after-replace card (or none) over the front file of `workspace`.
pub fn show_after(workspace: EntityId, after: Option<Entity<AfterReplace>>, cx: &mut App) {
    cx.default_global::<Overlays>().0.entry(workspace).or_default().after = after;
}

/// The preview to draw in place of the code of `file`, when it is the
/// front file of `workspace`.
pub fn preview_in(workspace: &WeakEntity<crate::workspace::Workspace>, file: EntityId, cx: &App) -> Option<AnyView> {
    let preview = cx.try_global::<Overlays>()?.0.get(&workspace.entity_id())?.preview.clone()?;
    front(workspace, file, cx).then(|| preview.into())
}

/// The after-replace card over `file`, the front file of `workspace`.
pub fn after_in(workspace: &WeakEntity<crate::workspace::Workspace>, file: EntityId, cx: &App) -> Option<AnyElement> {
    let after = cx.try_global::<Overlays>()?.0.get(&workspace.entity_id())?.after.clone()?;
    front(workspace, file, cx)
        .then(|| div().absolute().bottom(px(16.)).left_0().right_0().flex().justify_center().child(after).into_any_element())
}

/// Show the Replace with AI card (or none) over the front file of `workspace`.
pub fn show_card(workspace: EntityId, card: Option<AnyView>, cx: &mut App) {
    cx.default_global::<Overlays>().0.entry(workspace).or_default().card = card;
}

/// The Replace with AI card over `file`, the front file of `workspace`.
pub fn card_in(workspace: &WeakEntity<crate::workspace::Workspace>, file: EntityId, cx: &App) -> Option<AnyElement> {
    let card = cx.try_global::<Overlays>()?.0.get(&workspace.entity_id())?.card.clone()?;
    front(workspace, file, cx)
        .then(|| div().absolute().top(px(40.)).left_0().right_0().flex().justify_center().child(card).into_any_element())
}

fn front(workspace: &WeakEntity<crate::workspace::Workspace>, file: EntityId, cx: &App) -> bool {
    workspace.upgrade().and_then(|workspace| workspace.read(cx).active_file()).is_some_and(|front| front.entity_id() == file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn re(pattern: &str) -> Regex {
        Regex::new(pattern).unwrap()
    }

    #[test]
    fn skipped_lines_keep_their_matches() {
        let text = "let debounce = 1;\n// debounce lives in\nSelf { debounce }\n";
        let skip: HashSet<u32> = [2].into();
        let edits = edits(text, &re("debounce"), "debounce_ms", false, &skip, None);
        assert_eq!(edits.iter().map(|edit| edit.line).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(apply(text, &edits), "let debounce_ms = 1;\n// debounce lives in\nSelf { debounce_ms }\n");
    }

    #[test]
    fn groups_expand_only_in_a_pattern_search() {
        let text = "from_millis(150)\nfrom_millis(300)";
        let pattern = re(r"from_millis\((\d+)\)");
        let expanded = edits(text, &pattern, "Duration::from_millis($1)", true, &HashSet::new(), None);
        assert_eq!(expanded[1].with, "Duration::from_millis(300)");
        let literal = edits(text, &pattern, "x$1", false, &HashSet::new(), None);
        assert_eq!(literal[0].with, "x$1");
    }

    #[test]
    fn picks_change_only_the_lines_ai_chose() {
        let text = "pub debounce: u64,\nlet debounce = 2;\n";
        let picks: HashMap<u32, String> = [(1, "debounce_ms".to_owned())].into();
        let edits = edits(text, &re("debounce"), "", false, &HashSet::new(), Some(&picks));
        assert_eq!(apply(text, &edits), "pub debounce_ms: u64,\nlet debounce = 2;\n");
    }

    #[test]
    fn a_changed_line_shows_before_and_after_with_its_count() {
        let text = "a\r\nlet debounce = debounce * 2;\r\nb";
        let edits = edits(text, &re("debounce"), "d", false, &HashSet::new(), None);
        let changes = line_changes(text, &edits);
        assert_eq!(changes, [LineChange { line: 2, old: "let debounce = debounce * 2;".into(), new: "let d = d * 2;".into(), count: 2 }]);
    }

    #[test]
    fn a_bad_pattern_says_what_and_where() {
        let query = "settled(debounce";
        let error = Regex::new(query).unwrap_err().to_string();
        assert_eq!(pattern_error(query, &error), "Unclosed bracket after settled");
    }

    #[test]
    fn a_search_is_remembered_once_and_first() {
        let mut recent = vec![Recent { query: "TODO".into(), replace: None, kind: String::new() }];
        remember(&mut recent, Recent { query: "debounce".into(), replace: Some("debounce_ms".into()), kind: String::new() });
        remember(&mut recent, Recent { query: "TODO".into(), replace: None, kind: String::new() });
        assert_eq!(recent.iter().map(|recent| recent.query.as_str()).collect::<Vec<_>>(), ["TODO", "debounce"]);
        remember(&mut recent, Recent { query: "  ".into(), replace: None, kind: String::new() });
        assert_eq!(recent.len(), 2);
    }

    #[test]
    fn replacing_keeps_crlf_line_endings() {
        let regex = |pattern: &str| {
            crate::panes::sidebar::find::matcher(pattern, crate::panes::sidebar::find::Options { regex: true, ..Default::default() })
                .unwrap()
                .unwrap()
        };
        let text = "foo  \r\n// TODO later\r\nbaz";
        let trimmed = edits(text, &regex(r"\s+$"), "", true, &HashSet::new(), None);
        assert_eq!(apply(text, &trimmed), "foo\r\n// TODO later\r\nbaz");
        let done = edits(text, &regex("// TODO.*"), "// DONE", true, &HashSet::new(), None);
        assert_eq!(apply(text, &done), "foo  \r\n// DONE\r\nbaz");
        assert_eq!(line_changes(text, &done), [LineChange { line: 2, old: "// TODO later".into(), new: "// DONE".into(), count: 1 }]);
    }

    #[test]
    fn lines_moved_above_a_skipped_one_are_noticed() {
        let before = "a\nfoo()\nb\nfoo()\n";
        let anchors = line_texts(before, [2, 4]);
        assert!(lines_in_place(before, &anchors));
        assert!(lines_in_place(&before.replace('b', "c"), &anchors));
        assert!(!lines_in_place(&format!("new\n{before}"), &anchors));
    }
}
