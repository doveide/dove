//! Settings in a narrow window (sheet "Narrow windows · how the layout
//! adapts", Settings): the list of pages becomes a picker at the top, with
//! "‹ Code" back to the view and search beside it.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, input::Input};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{PAGES, SettingsView, nav_icon};
use crate::{
    kit::Control as _,
    theme::{tokens, with_alpha},
    views::ViewKind,
};

/// Whether the page picker's list is open.
fn picker_open(window: &mut Window, cx: &mut App) -> Entity<bool> {
    window.use_keyed_state(ElementId::Name("settings-page-picker".into()), cx, |_, _| false)
}

impl SettingsView {
    /// The bar over the page that stands in for the list of pages: back,
    /// the page shown (a click lists the others, and where changes apply),
    /// and search (which takes the picker's place while it is used).
    pub(super) fn render_picker_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = picker_open(window, cx);
        let is_open = *open.read(cx);
        let searching = !self.query.is_empty() || self.search.read(cx).focus_handle(cx).is_focused(window);
        let back_label = match self.back {
            ViewKind::Agents => "Agents",
            ViewKind::Changes => "Changes",
            ViewKind::Run => "Run",
            _ => "Code",
        };
        let page = PAGES.iter().find(|page| page.id == self.page).copied();
        let back = div()
            .id("settings-narrow-back")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .pl(px(6.))
            .pr(px(8.))
            .py(px(3.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border_strong)
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .control(accesskit::Role::Button, format!("Back to {back_label}"), &t)
            .on_click(cx.listener(|this, _, window, cx| this.leave(window, cx)))
            .child(Icon::new(IconName::ChevronLeft).size(px(12.)).text_color(t.text))
            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child(back_label));
        let middle = if searching {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(7.))
                .h(px(25.))
                .px(px(10.))
                .rounded(px(6.))
                .bg(t.surface_subtle)
                .border(px(1.5))
                .border_color(t.blue)
                .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_secondary))
                .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(px(12.5))))
                .child(
                    div()
                        .id("settings-narrow-search-clear")
                        .cursor_pointer()
                        .control(accesskit::Role::Button, "Clear the search", &t)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.clear_search(window, cx);
                            cx.notify();
                        }))
                        .child(Icon::new(IconName::X).size(px(14.)).text_color(t.text_muted)),
                )
                .into_any_element()
        } else {
            let toggle = open.clone();
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .id("settings-page-picker")
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .pt(px(4.))
                        .pb(px(4.))
                        .pl(px(10.))
                        .pr(px(8.))
                        .rounded(px(6.))
                        .bg(if is_open { t.surface_step(0.14) } else { t.surface_active })
                        .border_1()
                        .border_color(t.border_default)
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_active))
                        .control(accesskit::Role::ComboBox, format!("Settings page: {}", page.map_or("", |page| page.title)), &t)
                        .aria_expanded(is_open)
                        // Open (a press outside the list closes it).
                        .on_click(move |_, _, cx| {
                            toggle.update(cx, |open, cx| {
                                *open = true;
                                cx.notify();
                            })
                        })
                        .when_some(page, |this, page| {
                            this.child(Icon::new(page.icon).size(px(15.)).text_color(t.text_secondary))
                                .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(page.title))
                        })
                        .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_secondary)),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .id("settings-narrow-search")
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(25.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .control(accesskit::Role::Button, "Search settings", &t)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.search.read(cx).focus_handle(cx).focus(window, cx);
                            cx.notify();
                        }))
                        .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_secondary)),
                )
                .into_any_element()
        };
        let list = (is_open && !searching).then(|| {
            let project = self.root(cx).map(|root| super::rows::project_name(&root));
            let close = open.clone();
            div()
                .id("settings-page-list")
                .absolute()
                .top(px(14. + 25. + 4.))
                .left(px(16. + 71.))
                .w(px(240.))
                .flex()
                .flex_col()
                .gap(px(1.))
                .p(px(5.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(t.border_default)
                .rounded(px(10.))
                .shadow(vec![t.drop_shadow(14., 36., 0xb0)])
                .occlude()
                .role(accesskit::Role::ListBox)
                .on_mouse_down_out(move |_, _, cx| {
                    close.update(cx, |open, cx| {
                        *open = false;
                        cx.notify();
                    })
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .m(px(4.))
                        .p(px(2.))
                        .rounded(px(7.))
                        .bg(t.surface_subtle)
                        .child(self.scope_option("picker-scope-all", "All projects".into(), !self.project_only, false, &t, cx))
                        .child(self.scope_option(
                            "picker-scope-project",
                            format!("{} only", project.unwrap_or_else(|| "Project".into())).into(),
                            self.project_only,
                            true,
                            &t,
                            cx,
                        )),
                )
                .children(PAGES.iter().filter(|page| page.id.shown()).map(|page| {
                    let id = page.id;
                    let selected = self.page == id;
                    let open = open.clone();
                    div()
                        .id(ElementId::Name(format!("settings-pick-{}", page.title).into()))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(9.))
                        .h(px(28.))
                        .px(px(9.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(selected, |this| this.bg(with_alpha(t.blue, 0x2e)))
                        .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
                        .control(accesskit::Role::ListBoxOption, page.title, &t)
                        .aria_selected(selected)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            open.update(cx, |open, cx| {
                                *open = false;
                                cx.notify();
                            });
                            this.pick(id, window, cx);
                        }))
                        .child(nav_icon(id, page.icon, t.text_secondary))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(15.))
                                .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                                .text_color(t.text)
                                .child(page.title),
                        )
                }))
        });
        div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .pt(px(14.))
            .pb(px(4.))
            .px(px(16.))
            .child(back)
            .child(middle)
            // Drawn after the page under it (and taking its clicks), not
            // before it as the bar's own children are.
            .children(list.map(|list| deferred(list).with_priority(1)))
            .into_any_element()
    }
}
