//! Top functions (frame 12720's lower left island): every function of the
//! samples in view by self time, with its share as a bar. Click one to show
//! its source beside it and mark it in the flame graph; double-click to
//! open it in the editor.

use std::{ops::Range, rc::Rc};

use dove_profile::analysis::{self, FuncStat};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Profiler, flame::source_location, store};
use crate::{
    panes::{PaneDeps, SELECT_EASE, ease, ease_id, mix, problems::tile},
    theme::{Tokens, tokens},
};

pub const PANEL_NAME: &str = "dove.profile.top";

const ROW: f32 = 26.;
const BAR: f32 = 60.;
/// The busiest function's bar is this full.
const BAR_FULL: f32 = 0.82;

pub struct TopFunctionsPanel {
    deps: PaneDeps,
    store: Entity<Profiler>,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    filter: Entity<InputState>,
    filtering: bool,
    _subscriptions: Vec<Subscription>,
}

impl TopFunctionsPanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store(cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter functions…"));
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        Self {
            deps,
            store,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            filter,
            filtering: false,
            _subscriptions: subscriptions,
        }
    }

    fn toggle_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filtering = !self.filtering;
        if self.filtering {
            self.filter.update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.filter.update(cx, |input, cx| input.set_value("", window, cx));
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    /// The functions shown: all with samples, or those matching the filter.
    fn rows(&self, cx: &App) -> Rc<[FuncStat]> {
        let store = self.store.read(cx);
        let (Some(loaded), Some(view)) = (&store.loaded, &store.view) else {
            return Rc::from([]);
        };
        let query = self.filter.read(cx).value().to_lowercase();
        if !self.filtering || query.trim().is_empty() {
            return view.stats.clone().into();
        }
        view.stats
            .iter()
            .filter(|stat| loaded.profile.funcs[stat.func as usize].name.to_lowercase().contains(query.trim()))
            .copied()
            .collect()
    }

    fn open_source(&self, func: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, line)) = source_location(self.store.read(cx), func) else {
            return;
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, 0, window, cx));
        });
    }

    fn render_row(&self, stat: FuncStat, max_self: f64, total: f64, selected: Option<u32>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let Some(loaded) = &store.loaded else {
            return Empty.into_any_element();
        };
        let func = stat.func;
        let name: SharedString = loaded.profile.funcs[func as usize].name.clone().into();
        let is_selected = selected == Some(func);
        let on = ease(
            ease_id("profile-top-selected", u64::from(func) << 16 | cx.entity_id().as_u64() & 0xffff),
            if is_selected { 1. } else { 0. },
            SELECT_EASE,
            window,
            cx,
        );
        let fill = if max_self > 0. { (stat.self_weight / max_self) as f32 * BAR_FULL } else { 0. };
        h_flex()
            .id(("profile-top-fn", func as usize))
            .h(px(ROW))
            .flex_none()
            .px(px(12.))
            .gap(px(10.))
            .rounded(px(6.))
            .bg(t.accent_tint.opacity(on))
            .when(!is_selected, |this| this.hover(|style| style.bg(t.hover_bg)))
            .cursor_pointer()
            .child(
                div()
                    .flex_none()
                    .relative()
                    .w(px(BAR))
                    .h(px(6.))
                    .rounded(px(3.))
                    .bg(t.border)
                    .child(div().absolute().left_0().top_0().h_full().w(px(BAR * fill)).rounded(px(3.)).bg(t.accent)),
            )
            .child(cell(analysis::format_percent(stat.self_weight / total), 44., t.text, &t))
            .child(cell(analysis::format_percent(stat.total / total), 48., t.text_muted, &t))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(mix(t.text_secondary, t.text, on))
                    .child(name.clone()),
            )
            .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.store.update(cx, |store, cx| store.select(Some(func), cx));
                if event.click_count() >= 2 {
                    this.open_source(func, window, cx);
                }
            }))
            .into_any_element()
    }
}

fn cell(text: String, width: f32, color: Hsla, t: &Tokens) -> Div {
    div()
        .flex_none()
        .w(px(width))
        .font_family(t.mono_font.clone())
        .text_size(px(11.5))
        .text_color(color)
        .child(text)
}

impl EventEmitter<PanelEvent> for TopFunctionsPanel {}

impl Focusable for TopFunctionsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for TopFunctionsPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for TopFunctionsPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Top functions".into())
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let ranged = self.store.read(cx).range.is_some();
        h_flex()
            .gap(px(8.))
            .min_w_0()
            .child(tile(IconName::ListChecks, t.text_secondary))
            .child(div().flex_none().child("Top functions"))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(t.text_muted)
                    .child(if ranged { "by self time · in the selected range" } else { "by self time" }),
            )
    }

    /// The filter button.
    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let on = self.filtering;
        Some(
            div()
                .id("profile-top-filter")
                .flex_none()
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .when(on, |this| this.bg(t.accent_tint))
                .cursor_pointer()
                .hover(|style| style.bg(t.hover_bg))
                .child(Icon::new(IconName::Funnel).size(px(15.)).text_color(if on { t.accent } else { t.text_muted }))
                .tooltip(|window, cx| Tooltip::new("Filter functions").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.toggle_filter(window, cx))),
        )
    }

    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let selected = self.store.read(cx).selected;
        let this = cx.entity();
        menu.item(
            PopupMenuItem::new("Open in editor")
                .icon(IconName::FileCode)
                .disabled(selected.is_none_or(|func| source_location(self.store.read(cx), func).is_none()))
                .on_click(move |_, window, cx| {
                    this.update(cx, |panel, cx| {
                        if let Some(func) = panel.store.read(cx).selected {
                            panel.open_source(func, window, cx);
                        }
                    })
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

impl Render for TopFunctionsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let rows = self.rows(cx);
        let store = self.store.read(cx);
        let total = store.view.as_ref().map_or(1., |view| view.weights.total.max(1.));
        let max_self = store.view.as_ref().and_then(|view| view.stats.first()).map_or(0., |stat| stat.self_weight);
        let selected = store.selected;
        let has_profile = store.loaded.is_some();
        let count = rows.len();
        let header = h_flex()
            .flex_none()
            .h(px(20.))
            .px(px(12.))
            .gap(px(10.))
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .child(div().w(px(BAR)).flex_none())
            .child(div().w(px(44.)).flex_none().child("self"))
            .child(div().w(px(48.)).flex_none().child("total"))
            .child(div().flex_1().child("function"));
        v_flex()
            .id("dove-profile-top")
            .track_focus(&self.focus_handle)
            .size_full()
            .px(px(8.))
            .py(px(6.))
            .gap(px(1.))
            .font_family(t.ui_font.clone())
            .when(self.filtering, |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .mx(px(4.))
                        .mb(px(4.))
                        .h(px(28.))
                        .px(px(10.))
                        .gap(px(8.))
                        .rounded(px(8.))
                        .bg(t.well_bg)
                        .border_1()
                        .border_color(t.border)
                        .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                        .child(div().flex_1().min_w_0().child(Input::new(&self.filter).small().appearance(false).cleanable(true))),
                )
            })
            .map(|this| {
                if !has_profile {
                    return this.child(
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child("Record or open a profile to see where the time goes"),
                    );
                }
                this.child(header).child(
                    uniform_list(
                        "profile-top-functions",
                        count,
                        cx.processor(move |this, range: Range<usize>, window, cx| {
                            range
                                .map(|ix| this.render_row(rows[ix], max_self, total, selected, window, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .flex_1()
                    .track_scroll(&self.scroll),
                )
            })
    }
}
