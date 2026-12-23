//! The find bar ("Editor · more interactions", Find (Ctrl F)): a raised card
//! at the code's top right with the query field and its Aa, W and .*
//! options, "1 of 8", previous and next, "By meaning" and close. Matches
//! are lit in the code (the current one brighter, its line tinted) and
//! marked on the scrollbar. The chevron at the left opens the Replace row
//! (Ctrl H).
//!
//! By meaning: the query is a description; AI turns it into searches (the
//! sidebar's, `sidebar::find`), and what they find in this file are the
//! matches.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    input::{
        Input, InputEvent, InputState, LineBackground, LineBackgroundCollection, OverviewRulerDecoration,
        OverviewRulerDecorationCollection, OverviewRulerLane, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle,
        RopeExt as _,
    },
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use regex::Regex;

use super::FilePanel;
use crate::{
    panes::sidebar::find::{self as search, Options},
    theme::{Tokens, tokens, with_alpha},
};

/// The bar's distance from the code's top and from the pane's right edge.
const TOP: f32 = 36.;
const RIGHT: f32 = 57.;

/// By meaning's state.
enum Meaning {
    Off,
    /// AI is turning the description into searches (the task is held so it
    /// runs).
    Asking {
        _task: Task<()>,
    },
    /// The searches it made, as one expression.
    Found(Regex),
}

pub(super) struct FindBar {
    query: Entity<InputState>,
    replace: Entity<InputState>,
    options: Options,
    /// Showing the Replace row.
    replacing: bool,
    meaning: Meaning,
    matches: Vec<Range<usize>>,
    /// What found `matches`; its groups fill `$1` in a regex Replace.
    pattern: Option<Regex>,
    current: Option<usize>,
    /// Why the query matches nothing it could (a bad pattern, AI failing).
    error: Option<SharedString>,
    marks: RangeDecorationCollection,
    /// The current match's line, tinted.
    line: LineBackgroundCollection,
    ruler: OverviewRulerDecorationCollection,
    /// By meaning is picked: the query is a description.
    by_meaning: bool,
    _subscriptions: Vec<Subscription>,
}

impl FilePanel {
    /// Ctrl F (or Ctrl H with `replace`): the bar, its field focused and
    /// holding the selection when one is on a single line.
    pub(super) fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered || self.is_loading() {
            return;
        }
        let selected = self.editor.read(cx).selected_text().to_string();
        if self.find.is_none() {
            let query = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
            let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder("Replace"));
            let (marks, line, ruler) = self.editor.update(cx, |editor, cx| {
                (
                    editor.create_range_decorations_collection(Vec::new(), cx),
                    editor.create_line_backgrounds_collection(Vec::new(), cx),
                    editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
                )
            });
            let subscriptions = vec![
                cx.subscribe_in(&query, window, |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        // A new description forgets the searches made for
                        // the last one.
                        if let Some(find) = this.find.as_mut().filter(|find| find.by_meaning) {
                            find.meaning = Meaning::Off;
                            find.error = None;
                        }
                        this.refresh_find(true, cx);
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        if this.find.as_ref().is_some_and(|find| find.by_meaning && matches!(find.meaning, Meaning::Off)) {
                            this.ask_by_meaning(cx);
                        } else {
                            this.step_find(if *shift { -1 } else { 1 }, window, cx);
                        }
                    }
                    _ => {}
                }),
                cx.subscribe_in(&replace_input, window, |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.replace_current(window, cx);
                    }
                }),
            ];
            self.find = Some(FindBar {
                query,
                replace: replace_input,
                options: Options::default(),
                replacing: false,
                meaning: Meaning::Off,
                matches: Vec::new(),
                pattern: None,
                current: None,
                error: None,
                marks,
                line,
                ruler,
                by_meaning: false,
                _subscriptions: subscriptions,
            });
        }
        let Some(find) = &mut self.find else { return };
        find.replacing |= replace && !self.view_only;
        let query = find.query.clone();
        query.update(cx, |query, cx| {
            if !selected.is_empty() && !selected.contains('\n') {
                query.set_value(selected, window, cx);
            }
            query.focus(window, cx);
            query.select_all(window, cx);
        });
        self.find_open = true;
        self.refresh_find(true, cx);
    }

    /// Escape or ×: the bar and the marks go, the editor gets the keys.
    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        self.find_open = false;
        if let Some(find) = &mut self.find {
            find.marks.set(Vec::new(), cx);
            find.line.set(Vec::new(), cx);
            find.ruler.set(Vec::new(), cx);
            find.meaning = Meaning::Off;
        }
        self.editor.update(cx, |editor, cx| editor.focus(window, cx));
        cx.notify();
    }

    /// Find the query again (it, the options or the text changed); with
    /// `from_cursor` the current match is the first at or after the cursor.
    pub(super) fn refresh_find(&mut self, from_cursor: bool, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        let (text, cursor) = {
            let editor = self.editor.read(cx);
            (editor.text().to_string(), editor.cursor())
        };
        let Some(find) = &mut self.find else { return };
        let query = find.query.read(cx).value().to_string();
        let pattern = match (&find.meaning, find.by_meaning) {
            (Meaning::Found(pattern), true) => Some(pattern.clone()),
            (_, true) => None,
            (_, false) => {
                let pattern = search::matcher(&query, find.options);
                find.error = pattern.as_ref().err().map(|err| SharedString::from(err.clone()));
                pattern.ok().flatten()
            }
        };
        find.matches = pattern.as_ref().map(|pattern| find_all(pattern, &text)).unwrap_or_default();
        find.pattern = pattern;
        let keep = find.current.filter(|ix| !from_cursor && *ix < find.matches.len());
        find.current = keep.or_else(|| first_from(&find.matches, cursor));
        self.show_find_marks(cx);
    }

    /// Light the matches, the current one brighter and its line tinted,
    /// and mark them on the scrollbar.
    fn show_find_marks(&mut self, cx: &mut Context<Self>) {
        let t = tokens(cx);
        let Some(find) = &self.find else { return };
        let marks = find
            .matches
            .iter()
            .enumerate()
            .map(|(ix, range)| {
                let alpha = if Some(ix) == find.current { 0x73 } else { 0x38 };
                // 16802's match: 18px tall, radius 3.
                RangeDecoration::new(range.clone())
                    .with_style(RangeDecorationStyle::Chip { height: px(18.), radius: px(3.) })
                    .with_color(with_alpha(t.yellow, alpha))
            })
            .collect();
        let line = find.current.and_then(|ix| find.matches.get(ix)).map(|range| {
            let rope = self.editor.read(cx).text();
            let row = rope.offset_to_point(range.start).row;
            LineBackground::new(rope.line_start_offset(row)..rope.line_end_offset(row).max(range.end), with_alpha(t.yellow, 0x1f))
        });
        // Cap scrollbar overview marks so thousands of find hits do not stall
        // `layout_overview_ruler` with O(M log N) rope lookups per frame.
        const MAX_RULER_MARKS: usize = 1000;
        let step = (find.matches.len() / MAX_RULER_MARKS).max(1);
        let ruler = find
            .matches
            .iter()
            .step_by(step)
            .take(MAX_RULER_MARKS)
            .map(|range| OverviewRulerDecoration::new(range.clone()).with_lane(OverviewRulerLane::Full).with_color(t.yellow))
            .collect();
        find.marks.set(marks, cx);
        find.line.set(line.into_iter().collect(), cx);
        find.ruler.set(ruler, cx);
        cx.notify();
    }

    /// The next (`step` 1) or previous (-1) match, selected and scrolled to.
    fn step_find(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let count = find.matches.len();
        if count == 0 {
            return;
        }
        let next = match find.current {
            Some(ix) => (ix as isize + step).rem_euclid(count as isize) as usize,
            None => 0,
        };
        find.current = Some(next);
        let range = find.matches[next].clone();
        let query = find.query.clone();
        self.select_match(range, window, cx);
        // The keys stay in the field.
        query.update(cx, |query, cx| query.focus(window, cx));
        self.show_find_marks(cx);
    }

    fn select_match(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            let position = editor.text().offset_to_position(range.start);
            editor.set_cursor_position(position, window, cx);
            editor.set_selected_range(range, cx);
        });
    }

    /// Replace the current match and go on to the next.
    fn replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view_only {
            return;
        }
        let Some(find) = &self.find else { return };
        let Some(range) = find.current.and_then(|ix| find.matches.get(ix)).cloned() else { return };
        let Some(pattern) = &find.pattern else { return };
        let text = self.editor.read(cx).text().to_string();
        let with = replacement(pattern, &text, &range, &find.replace.read(cx).value(), find.options.regex);
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(range.clone(), cx);
            editor.replace(with.clone(), window, cx);
        });
        self.refresh_find(false, cx);
        if let Some(find) = &mut self.find {
            // The next match starts where the replaced one did.
            find.current = first_from(&find.matches, range.start + with.len());
        }
        self.show_find_marks(cx);
    }

    /// Replace every match, as one edit.
    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view_only {
            return;
        }
        let Some(find) = &self.find else { return };
        let Some(pattern) = &find.pattern else { return };
        if find.matches.is_empty() {
            return;
        }
        let with = find.replace.read(cx).value().to_string();
        let text = self.editor.read(cx).text().to_string();
        let replaced = replace_ranges(&text, &find.matches, |range| replacement(pattern, &text, range, &with, find.options.regex));
        let cursor = self.editor.read(cx).cursor_position();
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(0..editor.text().len(), cx);
            editor.replace(replaced, window, cx);
            editor.set_cursor_position(cursor, window, cx);
        });
        self.refresh_find(true, cx);
    }

    /// By meaning, on or off; on, Enter asks AI.
    fn toggle_meaning(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        find.by_meaning = !find.by_meaning;
        find.meaning = Meaning::Off;
        find.error = None;
        self.refresh_find(true, cx);
    }

    /// Ask AI for searches that find what the query describes.
    fn ask_by_meaning(&mut self, cx: &mut Context<Self>) {
        let place = self.deps.project.read(cx).relative(&self.path).unwrap_or_else(|| self.path.to_string_lossy().into_owned());
        let Some(find) = &mut self.find else { return };
        let description = find.query.read(cx).value().trim().to_string();
        if description.is_empty() {
            return;
        }
        let prompt = search::meaning_prompt(&description, None, &[place]);
        let task = cx.spawn(async move |this, cx| {
            let answer =
                cx.background_executor()
                    .spawn(async move {
                        dove_agents::native::complete("runner", search::MEANING_SYSTEM, &prompt).map_err(|err| format!("{err:#}"))
                    })
                    .await;
            let _ = this.update(cx, |this, cx| {
                let found = answer.and_then(|answer| search::meaning_patterns(&answer)).and_then(|patterns| search::any_of(&patterns));
                let Some(find) = &mut this.find else { return };
                if !matches!(find.meaning, Meaning::Asking { .. }) {
                    return;
                }
                match found {
                    Ok(pattern) => find.meaning = Meaning::Found(pattern),
                    Err(reason) => {
                        find.meaning = Meaning::Off;
                        find.error = Some(reason.into());
                    }
                }
                this.refresh_find(true, cx);
            });
        });
        find.meaning = Meaning::Asking { _task: task };
        find.error = None;
        self.refresh_find(true, cx);
    }

    pub(super) fn render_find(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref().filter(|_| self.find_open)?;
        let t = tokens(cx);
        let focused = find.query.read(cx).focus_handle(cx).is_focused(window);
        let meaning = find.by_meaning;
        let count: SharedString = match (&find.meaning, &find.error) {
            (Meaning::Asking { .. }, _) => "Asking AI…".into(),
            (_, Some(error)) => error.clone(),
            _ => count_label(find.current, find.matches.len(), !find.query.read(cx).value().is_empty()).into(),
        };
        let erred = find.error.is_some();
        // The box is the icon's own size (16802: the bar's icons sit 6px apart).
        let icon_button = |id: &'static str, icon: IconName, size: f32, enabled: bool| {
            div()
                .id(id)
                .flex_none()
                .size(px(size))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .when(enabled, |this| this.cursor_pointer().hover(|this| this.bg(t.surface_hover)))
                .child(Icon::new(icon).size(px(size)).text_color(if enabled { t.text_secondary } else { t.text_faint }))
        };
        let has_matches = !find.matches.is_empty();
        // With the replace row the bar is 164414's: 400 wide, 28px fields,
        // arrows and close in 22px boxes, and no By meaning (meaning
        // matches aren't text to swap).
        let replacing = find.replacing;
        let boxed = |id: &'static str, icon: IconName, size: f32, enabled: bool| {
            if replacing {
                icon_button(id, icon, size, enabled).size(px(22.)).rounded(px(5.))
            } else {
                icon_button(id, icon, size, enabled)
            }
        };
        let main =
            h_row()
                .gap(px(6.))
                .child(
                    icon_button(
                        "find-replace",
                        if find.replacing { IconName::ChevronDown } else { IconName::ChevronRight },
                        12.,
                        !self.view_only,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let view_only = this.view_only;
                        if let Some(find) = &mut this.find {
                            find.replacing = !find.replacing && !view_only;
                            if find.replacing {
                                find.replace.update(cx, |input, cx| input.focus(window, cx));
                            }
                        }
                        cx.notify();
                    })),
                )
                .child(
                    h_row()
                        .when(replacing, |this| this.flex_1().min_w_0().h(px(28.)))
                        .when(!replacing, |this| this.w(px(200.)).h(px(26.)))
                        .pl(px(8.))
                        .pr(px(4.))
                        .gap(px(4.))
                        .rounded(px(6.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(if focused { with_alpha(t.blue, 0xcc) } else { t.border_subtle })
                        .when(meaning, |this| this.child(Icon::new(IconName::Sparkles).flex_none().size(px(12.)).text_color(t.purple)))
                        .child(div().flex_1().min_w_0().child(
                            Input::new(&find.query).small().appearance(false).px_0().text_size(px(12.5)).placeholder_color(t.text_faint),
                        ))
                        .when(!meaning, |this| {
                            this.child(option("find-case", "Aa", find.options.case, &t).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_find_option(|options| &mut options.case, cx)),
                            ))
                            .child(option("find-word", "W", find.options.word, &t).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_find_option(|options| &mut options.word, cx)),
                            ))
                            .child(option("find-regex", ".*", find.options.regex, &t).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_find_option(|options| &mut options.regex, cx)),
                            ))
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .min_w(px(31.))
                        .max_w(px(160.))
                        .truncate()
                        .text_size(px(12.))
                        .text_color(if erred { t.red } else { t.text_secondary })
                        .child(count),
                )
                .child(
                    boxed(
                        "find-prev",
                        if replacing { IconName::ArrowUp } else { IconName::ChevronUp },
                        if replacing { 14. } else { 11. },
                        has_matches,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.step_find(-1, window, cx))),
                )
                .child(
                    boxed("find-next", IconName::ArrowDown, 12., has_matches)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.step_find(1, window, cx))),
                )
                .when(!replacing, |this| {
                    this.child(div().flex_none().w(px(1.)).h(px(16.)).bg(t.surface_active)).child(
                        h_row()
                            .id("find-by-meaning")
                            .gap(px(4.))
                            .rounded(px(4.))
                            .cursor_pointer()
                            .when(meaning, |this| this.bg(with_alpha(t.purple, 0x1f)))
                            .hover(|this| this.bg(with_alpha(t.purple, 0x14)))
                            .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                            .child(div().text_size(px(12.)).text_color(t.purple).whitespace_nowrap().child("By meaning"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_meaning(cx))),
                    )
                })
                .child(
                    boxed("find-close", IconName::X, 16., true)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_find(window, cx))),
                );
        let replace_focused = find.replace.read(cx).focus_handle(cx).is_focused(window);
        let total = find.matches.len();
        let replace_row = find.replacing.then(|| {
            h_row()
                .w_full()
                .gap(px(6.))
                .pl(px(20.))
                .child(
                    h_row()
                        .flex_1()
                        .min_w_0()
                        .h(px(28.))
                        .pl(px(8.))
                        .pr(px(4.))
                        .rounded(px(6.))
                        .bg(t.input_bg)
                        .border(px(if replace_focused { 1.5 } else { 1. }))
                        .border_color(if replace_focused { t.blue } else { t.border_default })
                        .child(div().flex_1().min_w_0().child(
                            Input::new(&find.replace).small().appearance(false).px_0().text_size(px(12.5)).placeholder_color(t.text_faint),
                        )),
                )
                .child(
                    outline_button("find-replace-one", "Replace".into(), has_matches, &t)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.replace_current(window, cx))),
                )
                .child(
                    outline_button(
                        "find-replace-all",
                        if total > 0 { format!("All {total}").into() } else { "All".into() },
                        has_matches,
                        &t,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.replace_all(window, cx))),
                )
        });
        Some(
            div()
                .id("find-bar")
                .absolute()
                .top(px(TOP))
                .right(px(RIGHT))
                .occlude()
                .flex()
                .flex_col()
                .when(replacing, |this| this.w(px(400.)).gap(px(6.)).p(px(8.)))
                .when(!replacing, |this| this.gap(px(5.)).py(px(5.)).px(px(6.)))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.border_default)
                .rounded(px(9.))
                .shadow(vec![Tokens::drop_shadow(&t, 8., 20., if replacing { 0xa0 } else { 0x80 })])
                .font_family(t.ui_font.clone())
                .on_action(cx.listener(|this, _: &gpui_kit::component::input::Escape, window, cx| this.close_find(window, cx)))
                .child(main)
                .children(replace_row)
                .into_any_element(),
        )
    }

    fn toggle_find_option(&mut self, option: impl FnOnce(&mut Options) -> &mut bool, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            let on = option(&mut find.options);
            *on = !*on;
        }
        self.refresh_find(true, cx);
    }
}

/// An item row: centred, left to right.
fn h_row() -> Div {
    div().flex().flex_row().items_center().flex_none()
}

/// An option toggle (Aa, W, .*): 22×20, blue when on.
fn option(id: &'static str, label: &'static str, on: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(22.))
        .h(px(20.))
        .rounded(px(4.))
        .cursor_pointer()
        .when(on, |this| this.bg(with_alpha(t.blue, 0x40)))
        .when(!on, |this| this.hover(|this| this.bg(t.surface_hover)))
        .font_family(t.mono_font.clone())
        .font_weight(FontWeight::MEDIUM)
        .text_size(px(10.5))
        .text_color(if on { t.blue } else { t.text_muted })
        .child(label)
}

/// The replace row's outlined buttons ("Replace", "All 8"): 23px, padded 3/10.
fn outline_button(id: &'static str, label: SharedString, enabled: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .py(px(3.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_strong)
        .text_size(px(12.))
        .line_height(px(15.))
        .text_color(if enabled { t.text } else { t.text_faint })
        .whitespace_nowrap()
        .when(enabled, |this| this.cursor_pointer().hover(|this| this.bg(t.surface_hover)))
        .child(label)
}

/// Maximum matches collected per find pass so typing a common character in a
/// 60+ MB file never allocates millions of range decorations and stalls the UI.
const MAX_FIND_MATCHES: usize = 10_000;

/// Every non-empty match of `pattern` in `text`, as byte ranges (up to [`MAX_FIND_MATCHES`]).
fn find_all(pattern: &Regex, text: &str) -> Vec<Range<usize>> {
    pattern.find_iter(text).filter(|found| !found.is_empty()).take(MAX_FIND_MATCHES).map(|found| found.range()).collect()
}

/// The first match at or after `offset`, else the first (the search wraps).
fn first_from(matches: &[Range<usize>], offset: usize) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    Some(matches.iter().position(|range| range.end > offset).unwrap_or(0))
}

/// "1 of 8", "No results" for a query that finds nothing, nothing without
/// a query.
fn count_label(current: Option<usize>, total: usize, has_query: bool) -> String {
    match (current, total) {
        (_, 0) if has_query => "No results".into(),
        (_, 0) => String::new(),
        (Some(ix), total) => format!("{} of {total}", ix + 1),
        (None, total) => format!("{total} found"),
    }
}

/// What replaces the match of `pattern` at `range` in `text`: `with`, its
/// `$1` and `${name}` filled from the match's groups when `expand` (the
/// regex option is on), as the sidebar's Replace does.
fn replacement(pattern: &Regex, text: &str, range: &Range<usize>, with: &str, expand: bool) -> String {
    match pattern.captures_at(text, range.start) {
        Some(caps) if expand && caps.get(0).is_some_and(|found| found.range() == *range) => {
            let mut out = String::new();
            caps.expand(with, &mut out);
            out
        }
        _ => with.to_owned(),
    }
}

/// `text` with every one of the sorted, disjoint `ranges` replaced by what
/// `with` gives for it.
fn replace_ranges(text: &str, ranges: &[Range<usize>], with: impl Fn(&Range<usize>) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for range in ranges {
        out.push_str(&text[at..range.start]);
        out.push_str(&with(range));
        at = range.end;
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    // Not `super::*`: it brings in `gpui::test` (through `gpui_kit::*`).
    use super::{Options, count_label, find_all, first_from, replace_ranges, replacement, search};

    #[test]
    fn whole_words_skip_longer_names() {
        let pattern = search::matcher("debounce", Options { word: true, ..Options::default() }).unwrap().unwrap();
        let text = "let debounce = debounce_ms; settled(debounce)";
        assert_eq!(find_all(&pattern, text), vec![4..12, 36..44]);
    }

    #[test]
    fn the_current_match_is_the_first_from_the_cursor_and_wraps() {
        let matches = vec![4..12, 37..45];
        assert_eq!(first_from(&matches, 0), Some(0));
        assert_eq!(first_from(&matches, 13), Some(1));
        assert_eq!(first_from(&matches, 46), Some(0));
        assert_eq!(first_from(&[], 3), None);
    }

    #[test]
    fn the_count_reads_as_the_design_writes_it() {
        assert_eq!(count_label(Some(0), 8, true), "1 of 8");
        assert_eq!(count_label(None, 0, true), "No results");
        assert_eq!(count_label(None, 0, false), "");
    }

    #[test]
    fn replacing_every_match_keeps_the_text_between() {
        assert_eq!(replace_ranges("a debounce b debounce", &[2..10, 13..21], |_| "wait".into()), "a wait b wait");
        assert_eq!(replace_ranges("abc", &[], |_| "x".into()), "abc");
    }

    #[test]
    fn a_regex_replace_fills_in_the_groups() {
        let text = "sam@dove.dev, lena@dove.dev";
        let pattern = search::matcher(r"(\w+)@", Options { regex: true, ..Options::default() }).unwrap().unwrap();
        let matches = find_all(&pattern, text);
        assert_eq!(
            replace_ranges(text, &matches, |range| replacement(&pattern, text, range, "$1 at ", true)),
            "sam at dove.dev, lena at dove.dev"
        );
        assert_eq!(replacement(&pattern, text, &matches[1], "$1", false), "$1");
    }
}
