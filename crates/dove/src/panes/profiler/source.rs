//! The hot source (frame 12720's lower right island): the selected
//! function's file with a heat gutter, the time spent on each line (the
//! line itself and what it called) as a label and a bar, the hottest line
//! tinted. The header says how long the function took.

use std::{ops::Range, path::PathBuf, rc::Rc};

use dove_profile::analysis::{self, LineStat};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Rope,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    highlighter::SyntaxHighlighter,
    menu::{PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Profiler, flame::source_location, store};
use crate::{
    panes::{PaneDeps, file_icon, language_for},
    theme::tokens,
};

pub const PANEL_NAME: &str = "dove.profile.source";

/// Files bigger than this are not shown.
const MAX_FILE: u64 = 2 * 1024 * 1024;
const ROW: f32 = 21.;
const HEAT: f32 = 90.;
const HEAT_BAR: f32 = 30.;
const NUMBERS: f32 = 30.;

/// A file, split into lines with their highlights.
struct SourceFile {
    path: PathBuf,
    lines: Vec<SharedString>,
    highlights: Vec<Vec<(Range<usize>, HighlightStyle)>>,
}

/// What the gutter shows for the selected function.
struct Heat {
    func: u32,
    /// By line number (1-based); index 0 unused.
    lines: Vec<Option<LineStat>>,
    max: f64,
    hottest: u32,
    total: f64,
}

pub struct HotSourcePanel {
    deps: PaneDeps,
    store: Entity<Profiler>,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    file: Option<Rc<SourceFile>>,
    loading: Option<PathBuf>,
    load_task: Option<Task<()>>,
    heat: Option<Rc<Heat>>,
    /// The function and view the heat is for.
    heat_for: Option<(u32, usize)>,
    _subscriptions: Vec<Subscription>,
}

impl HotSourcePanel {
    pub fn new(deps: PaneDeps, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store(cx);
        let subscriptions = vec![cx.observe(&store, |this, _, cx| this.follow(cx))];
        let mut this = Self {
            deps,
            store,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            file: None,
            loading: None,
            load_task: None,
            heat: None,
            heat_for: None,
            _subscriptions: subscriptions,
        };
        this.follow(cx);
        this
    }

    /// The store changed: recompute the heat and load the file when the
    /// selected function (or the samples in view) did.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let (Some(loaded), Some(view), Some(func)) = (store.loaded.clone(), store.view.clone(), store.selected) else {
            cx.notify();
            return;
        };
        let key = (func, Rc::as_ptr(&view) as usize);
        if self.heat_for != Some(key) {
            self.heat_for = Some(key);
            let (stats, total) = analysis::func_lines(&loaded.profile, &view.weights, func);
            let last = stats.iter().map(|stat| stat.line).max().unwrap_or(0) as usize;
            let mut lines = vec![None; last + 1];
            for stat in &stats {
                lines[stat.line as usize] = Some(*stat);
            }
            let hottest = stats.iter().max_by(|a, b| a.total.total_cmp(&b.total));
            let changed_func = self.heat.as_ref().is_none_or(|heat| heat.func != func);
            self.heat = Some(Rc::new(Heat {
                func,
                max: hottest.map_or(0., |stat| stat.total),
                hottest: hottest.map_or(0, |stat| stat.line),
                lines,
                total,
            }));
            let path = loaded.profile.funcs[func as usize].file.clone().map(|path| {
                if path.is_relative() { store.root().join(path) } else { path }
            });
            match path {
                Some(path) if self.file.as_ref().is_none_or(|file| file.path != path) => self.load(path, cx),
                Some(_) if changed_func => self.reveal(cx),
                Some(_) => {}
                None => {
                    self.file = None;
                    self.loading = None;
                }
            }
        }
        cx.notify();
    }

    /// Scroll to the function: a couple of lines above where it starts (or
    /// its first hot line).
    fn reveal(&self, cx: &App) {
        let (Some(heat), Some(file)) = (&self.heat, &self.file) else {
            return;
        };
        let declared = self
            .store
            .read(cx)
            .loaded
            .as_ref()
            .map_or(0, |loaded| loaded.profile.funcs[heat.func as usize].line);
        let start = Some(declared)
            .filter(|line| *line > 0)
            .or_else(|| heat.lines.iter().flatten().map(|stat| stat.line).min())
            .unwrap_or(1);
        let row = (start as usize).saturating_sub(2).min(file.lines.len().saturating_sub(1));
        self.scroll.scroll_to_item(row, ScrollStrategy::Top);
    }

    fn load(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.loading = Some(path.clone());
        let read_path = path.clone();
        let read = cx.background_executor().spawn(async move {
            let meta = std::fs::metadata(&read_path).map_err(|err| err.to_string())?;
            if meta.len() > MAX_FILE {
                return Err(format!("{} is too big to show", read_path.display()));
            }
            std::fs::read_to_string(&read_path).map_err(|err| err.to_string())
        });
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let text = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.loading.as_ref() != Some(&path) {
                    return;
                }
                this.loading = None;
                match text {
                    Ok(text) => {
                        let file = highlight(path, &text, cx);
                        this.file = Some(Rc::new(file));
                        this.reveal(cx);
                    }
                    Err(err) => {
                        log::warn!("profile source: {err}");
                        this.file = None;
                    }
                }
                cx.notify();
            });
        }));
    }

    fn open_in_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(func) = self.store.read(cx).selected else {
            return;
        };
        let Some((path, line)) = source_location(self.store.read(cx), func) else {
            return;
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, 0, window, cx));
        });
    }

    fn render_line(&self, ix: usize, file: &SourceFile, heat: Option<&Heat>, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let number = ix + 1;
        let stat = heat.and_then(|heat| heat.lines.get(number).copied().flatten());
        let hottest = heat.is_some_and(|heat| heat.hottest as usize == number && heat.max > 0.);
        let fill = match (stat, heat) {
            (Some(stat), Some(heat)) if heat.max > 0. => (stat.total / heat.max) as f32 * 0.95,
            _ => 0.,
        };
        let text = file.lines[ix].clone();
        let highlights = file.highlights[ix].clone();
        h_flex()
            .w_full()
            .h(px(ROW))
            .when(hottest, |this| this.bg(t.danger.opacity(0.1)))
            .child(
                h_flex()
                    .flex_none()
                    .w(px(HEAT))
                    .pr(px(8.))
                    .gap(px(6.))
                    .justify_end()
                    .when_some(stat, |this, stat| {
                        this.child(
                            div()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(analysis::format_time_compact(stat.total)),
                        )
                        .child(
                            div()
                                .relative()
                                .flex_none()
                                .w(px(HEAT_BAR))
                                .h(px(6.))
                                .rounded(px(3.))
                                .bg(t.border)
                                .child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .top_0()
                                        .h_full()
                                        .w(px((HEAT_BAR * fill).max(1.)))
                                        .rounded(px(3.))
                                        .bg(t.danger),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(NUMBERS))
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.line_number)
                    .child(number.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.5))
                    .text_color(t.text)
                    .child(StyledText::new(text).with_highlights(highlights)),
            )
            .into_any_element()
    }
}

/// `text` split into lines, each with its syntax highlights.
fn highlight(path: PathBuf, text: &str, cx: &App) -> SourceFile {
    let mut highlighter = SyntaxHighlighter::new(language_for(&path));
    let rope = Rope::from(text);
    highlighter.update(None, &rope, None);
    let theme = cx.theme().highlight_theme.clone();
    let styles = highlighter.styles(&(0..text.len()), &*theme);
    let mut lines = Vec::new();
    let mut highlights = Vec::new();
    let mut start = 0;
    // Styles come in order; `first` is the first that may reach this line
    // (a block comment can span several).
    let mut first = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        let shown = line.strip_suffix('\r').unwrap_or(line);
        let shown_end = start + shown.len();
        while first < styles.len() && styles[first].0.end <= start {
            first += 1;
        }
        let mut spans = Vec::new();
        for (range, style) in &styles[first..] {
            if range.start >= shown_end {
                break;
            }
            let from = range.start.max(start);
            let to = range.end.min(shown_end);
            if from < to {
                spans.push((from - start..to - start, *style));
            }
        }
        // Tabs as four spaces, as the editor shows them.
        let (shown, spans) = expand_tabs(shown, spans);
        lines.push(SharedString::from(shown));
        highlights.push(spans);
        start = end + 1;
    }
    SourceFile { path, lines, highlights }
}

/// `line` with tabs as four spaces, its highlight ranges moved to match.
fn expand_tabs(line: &str, spans: Vec<(Range<usize>, HighlightStyle)>) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    if !line.contains('\t') {
        return (line.to_owned(), spans);
    }
    let mut out = Vec::with_capacity(line.len() + 8);
    // Old byte offset → new byte offset.
    let mut map = Vec::with_capacity(line.len() + 1);
    for byte in line.bytes() {
        map.push(out.len());
        if byte == b'\t' {
            out.extend_from_slice(b"    ");
        } else {
            out.push(byte);
        }
    }
    map.push(out.len());
    let spans = spans.into_iter().map(|(range, style)| (map[range.start]..map[range.end], style)).collect();
    // Only ASCII tabs were replaced: still UTF-8.
    (String::from_utf8(out).unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()), spans)
}

impl EventEmitter<PanelEvent> for HotSourcePanel {}

impl Focusable for HotSourcePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for HotSourcePanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for HotSourcePanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(
            self.file
                .as_ref()
                .and_then(|file| file.path.file_name())
                .map_or_else(|| "Source".into(), |name| name.to_string_lossy().into_owned().into()),
        )
    }

    /// The file's icon and name.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let name = self.tab_name(cx).unwrap_or_default();
        h_flex()
            .gap(px(7.))
            .min_w_0()
            .map(|this| match &self.file {
                Some(file) => this.child(file_icon(&file.path, t.text_muted, &t).size(px(14.))),
                None => this.child(gpui_kit::component::Icon::new(IconName::FileCode).size(px(14.)).text_color(t.text_muted)),
            })
            .child(div().min_w_0().truncate().child(name))
    }

    /// "3.7 s in this function".
    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let heat = self.heat.as_ref()?;
        Some(
            div()
                .flex_none()
                .text_size(px(12.))
                .font_weight(FontWeight::NORMAL)
                .text_color(t.text_muted)
                .child(format!("{} in this function", analysis::format_time(heat.total))),
        )
    }

    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let this = cx.entity();
        let has_source = self
            .store
            .read(cx)
            .selected
            .is_some_and(|func| source_location(self.store.read(cx), func).is_some());
        menu.item(
            PopupMenuItem::new("Open in editor")
                .icon(IconName::FileCode)
                .disabled(!has_source)
                .on_click(move |_, window, cx| this.update(cx, |panel, cx| panel.open_in_editor(window, cx))),
        )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for HotSourcePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let name = store.selected_name().map(str::to_owned);
        let has_lines = store.loaded.as_ref().is_some_and(|loaded| loaded.has_lines);
        let samply = store
            .loaded
            .as_ref()
            .is_some_and(|loaded| loaded.profile.source == Some(dove_profile::Source::Samply));
        let empty = |message: String, detail: Option<&'static str>| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .p(px(16.))
                .child(div().text_size(px(12.5)).text_color(t.text_secondary).child(message))
                .children(detail.map(|detail| {
                    div()
                        .max_w(px(420.))
                        .text_center()
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(detail)
                }))
        };
        let body = match (&self.file, name) {
            (_, None) => empty("Select a function to see its hot lines".into(), None).into_any_element(),
            (None, Some(name)) if self.loading.is_some() => empty(format!("Opening {name}…"), None).into_any_element(),
            (None, Some(name)) => empty(
                format!("No source for {name}"),
                Some("The profile has no file for it: system code, or a binary without debug info."),
            )
            .into_any_element(),
            (Some(file), Some(_)) => {
                let file = file.clone();
                let heat = self.heat.clone();
                let count = file.lines.len();
                v_flex()
                    .size_full()
                    .when(!has_lines && samply, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .mx(px(10.))
                                .mt(px(6.))
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .bg(t.well_bg)
                                .text_size(px(12.))
                                .text_color(t.text_secondary)
                                .child(
                                    "Per-line times need llvm-symbolizer (LLVM) to read the binary's debug info. \
                                     Install LLVM and record again.",
                                ),
                        )
                    })
                    .child(
                        uniform_list(
                            "profile-source",
                            count,
                            cx.processor(move |this, range: Range<usize>, _, cx| {
                                range
                                    .map(|ix| this.render_line(ix, &file, heat.as_deref(), cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .flex_1()
                        .py(px(6.))
                        .track_scroll(&self.scroll),
                    )
                    .into_any_element()
            }
        };
        div()
            .id("dove-profile-source")
            .track_focus(&self.focus_handle)
            .size_full()
            .font_family(t.ui_font.clone())
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are plain tests.
    use std::prelude::rust_2024::test;

    #[test]
    fn tabs_expand_with_their_highlights() {
        let style = HighlightStyle::default();
        let (line, spans) = expand_tabs("\tif x {", vec![(1..3, style)]);
        assert_eq!(line, "    if x {");
        assert_eq!(spans[0].0, 4..6);
    }
}
