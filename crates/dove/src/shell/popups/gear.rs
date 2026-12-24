//! The settings gear's popover (frames "Dove IDE · Settings popover (gear)",
//! "Settings · the gear popover" and the gear's state of "Top bar · Ctrl K,
//! branch and settings"): quick controls for what people change most
//! (theme, text size, layout, the model and permission new tasks start
//! with, this month's spend) and every way into settings and help. Its
//! Layout › submenu opens left of it, beside its row, and Model for new
//! tasks › opens the model picker there.
//!
//! The values are the settings the Settings pages edit: the theme
//! preference, `appearance.ui_text_size`, the lead role's model, the
//! approval mode new tasks start in.

use gpui_kit::{
    base::Align,
    component::{
        Placement,
        tooltip::{ManagedTooltipExt as _, Tooltip},
    },
};

use super::*;
use crate::{
    actions::{OpenKeyboardShortcuts, OpenSettings},
    ai::{self, picker},
    chrome::provider_logo,
    panes::agents_panel::model_menu::short_name,
    settings::CodeLayout,
    shell::text_size,
    tasks::{ModelChoice, Permission},
    theme::{self, ThemePreference},
};

/// The popover's width.
pub(super) const WIDTH: f32 = 330.;
const LAYOUT_MENU_WIDTH: f32 = 236.;
/// Where the Layout row starts, from the popover's top edge.
const LAYOUT_ROW_TOP: f32 = 99.;
/// What the Model for new tasks row opens the model picker as.
pub(super) const MODEL_KEY: &str = "gear-model";
/// A submenu starts this far above its row, this far left of the popover.
const SUB_RISE: f32 = 8.;
const SUB_GAP: f32 = 2.;

const GITHUB_URL: &str = "https://github.com/doveide/dove";
const DISCORD_URL: &str = "https://discord.gg/doveai";
const GITHUB_LOGO: &str = "icons/brand/github.svg";
const DISCORD_LOGO: &str = "icons/brand/discord.svg";

/// "Follows Windows": what Auto follows, by platform.
fn system_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "the system"
    }
}

/// The Layout row's value: "Default" until a pane is hidden or moved.
fn layout_name(layout: CodeLayout) -> &'static str {
    if layout == CodeLayout::default() { "Default" } else { "Custom" }
}

/// "$12.40 of $50", "$12.40" without a budget, and how full the bar is.
fn spend_label(spent: f64, budget: Option<f64>) -> (String, Option<f32>) {
    // Rounding can leave a refund's dust: never "$-0.00".
    let spent = if spent > 0. { spent } else { 0. };
    let money = |usd: f64| if usd.fract().abs() < 0.005 { format!("${usd:.0}") } else { format!("${usd:.2}") };
    let spent_text = format!("${spent:.2}");
    match budget.filter(|budget| *budget > 0.) {
        Some(budget) => (format!("{spent_text} of {}", money(budget)), Some((spent / budget).clamp(0., 1.) as f32)),
        None => (spent_text, None),
    }
}

/// A model's mark: its provider's logo, a robot on this machine.
fn model_glyph(choice: &ModelChoice) -> Glyph {
    match provider_logo::logo(&choice.id, Some(&choice.provider)) {
        Some(logo) if logo.ends_with("anthropic.svg") => Glyph::Logo(logo, 12.),
        Some(logo) => Glyph::Logo(logo, 14.),
        None if choice.price.is_none() => Glyph::Icon(IconName::Bot, 19.),
        None => Glyph::Icon(IconName::Globe, 14.),
    }
}

impl ShellPopups {
    /// The popover's rows the keys move through, in order: Layout ›,
    /// Model for new tasks ›, then the items.
    pub(super) fn gear_lines(&self, cx: &App) -> Vec<Line> {
        let keys = |action: &dyn Action| binding(action, cx);
        let layout = self.workspace.upgrade().map(|workspace| workspace.read(cx).code_layout()).unwrap_or_default();
        let update_row = updates::gear_row(cx);
        vec![
            Line::Row(Row::new(Glyph::None, "Layout", Target::Sub(Sub::Layout)).detail(layout_name(layout)).sub()),
            Line::Row(Row::new(Glyph::None, "Model for new tasks", Target::PickModel).sub()),
            Line::Row(
                Row::new(Glyph::Icon(IconName::Settings, 19.), "All settings", Target::action(OpenSettings)).keys(keys(&OpenSettings)),
            ),
            Line::Row(
                Row::new(Glyph::Icon(IconName::Keyboard, 15.), "Keyboard shortcuts", Target::action(OpenKeyboardShortcuts))
                    .keys(Some(compact_chord(&crate::palette::shortcuts_keys()).into())),
            ),
            Line::Row(
                Row::new(Glyph::Icon(IconName::LayoutGrid, 19.), "Tools and MCP servers", Target::action(OpenMcpSettings))
                    .detail(format!("{} on", ai::tool_servers_on(cx))),
            ),
            Line::Row(
                Row::new(Glyph::Icon(update_row.icon, 15.), update_row.label, Target::CheckUpdates)
                    .detail(update_row.detail)
                    .accent(update_row.tone),
            ),
            Line::Row(Row::new(Glyph::Icon(IconName::FileText, 13.), "Docs", Target::action(OpenDocs)).external()),
            Line::Row(Row::new(Glyph::Logo(GITHUB_LOGO, 14.), "GitHub", Target::Url(GITHUB_URL)).detail("issues and releases").external()),
            Line::Row(Row::new(Glyph::Logo(DISCORD_LOGO, 14.), "Discord", Target::Url(DISCORD_URL)).detail("ask and chat").external()),
            Line::Row(Row::new(Glyph::Blank, "Quit Dove", Target::action(app_menu::Quit)).keys(keys(&app_menu::Quit))),
        ]
    }

    /// Open `sub` (None: close the one open).
    pub(super) fn set_sub(&mut self, sub: Option<Sub>, selected: usize, _: &mut Window, cx: &mut Context<Self>) {
        if self.sub.map(|(sub, _)| sub) == sub {
            return;
        }
        self.sub = sub.map(|sub| (sub, selected));
        cx.notify();
    }

    /// The popover opened: read what it shows that isn't kept in memory.
    pub(super) fn gear_opened(&mut self, cx: &mut Context<Self>) {
        self.selected = NONE;
        ai::refresh_spend(cx);
    }

    /// Model for new tasks ›: the model picker beside its row; a pick is
    /// the model new tasks start with, and closes the popover.
    pub(super) fn pick_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_sub(None, NONE, window, cx);
        let this = self.this.clone();
        picker::Request::new(MODEL_KEY, tasks::default_model(cx)).tools().side(picker::Side::Left).open(
            window,
            cx,
            move |model, _, window, cx| {
                tasks::use_model(model, cx);
                // After the picker gave the focus back to the popover, which
                // then gives it back to what had it.
                let this = this.clone();
                window.defer(cx, move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.close(window, cx));
                });
            },
        );
    }

    // Drawing.

    pub(super) fn render_gear(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let rows: Vec<Row> = self
            .gear_lines(cx)
            .into_iter()
            .filter_map(|line| match line {
                Line::Row(row) => Some(row),
                _ => None,
            })
            .collect();
        let item = |slot: usize| self.gear_item(slot, rows[slot].clone(), &t);
        let popover = div()
            .id("gear-popover")
            .flex()
            .flex_col()
            .w(px(WIDTH))
            .p(px(6.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .rounded(px(12.))
            .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
            .child(gear_section("Appearance", &t))
            .child(self.theme_control(&t, cx))
            .child(self.text_size_control(&t, cx))
            .child(self.gear_control(0, rows[0].clone(), &t, cx))
            .child(gear_separator(&t))
            .child(gear_section("AI", &t))
            .child(self.gear_control(1, rows[1].clone(), &t, cx))
            .child(self.permission_control(&t, cx))
            .child(self.spend_control(&t, cx))
            .child(gear_separator(&t))
            .children((2..5).map(&item))
            .child(gear_separator(&t))
            .children((5..9).map(&item))
            .child(gear_separator(&t))
            .child(item(9));
        let submenu = self.sub.map(|(sub, selected)| match sub {
            Sub::Layout => {
                self.menu("gear-layout-menu", &self.sub_lines(sub, cx), LAYOUT_MENU_WIDTH, Some(selected), true, &t).into_any_element()
            }
        });
        div()
            .relative()
            .child(popover)
            .when_some(submenu, |this, menu| {
                // The submenu hangs outside the popover: it records where,
                // for a press in it not to count as one outside, and keeps
                // the press from what lies under it.
                this.child(
                    div()
                        .absolute()
                        .top(px(LAYOUT_ROW_TOP - SUB_RISE))
                        .left(px(-LAYOUT_MENU_WIDTH - SUB_GAP))
                        .occlude()
                        .child(probe(self.sub_bounds.clone()))
                        .child(menu),
                )
            })
            .into_any_element()
    }

    /// Hovering a row selects it and opens its submenu (or puts the open
    /// one away).
    fn hover_row(&self, slot: Option<usize>, opens: Option<Sub>) -> impl Fn(&MouseMoveEvent, &mut Window, &mut App) + 'static {
        let this = self.this.clone();
        move |_, window, cx| {
            let _ = this.update(cx, |this, cx| {
                let selected = slot.unwrap_or(NONE);
                if this.selected != selected {
                    this.selected = selected;
                    cx.notify();
                }
                this.set_sub(opens, NONE, window, cx);
            });
        }
    }

    /// One of the popover's 34px control rows: its label, then `control`.
    fn control_row(&self, id: &'static str, label: &'static str, selected: bool, t: &Tokens) -> Stateful<Div> {
        div()
            .id(id)
            .role(accesskit::Role::Group)
            .aria_label(label)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(34.))
            .pl(px(10.))
            .pr(px(8.))
            .rounded(px(6.))
            .when(selected, |this| this.bg(t.surface_active))
            .child(div().flex_none().text_size(px(12.5)).text_color(t.text).whitespace_nowrap().child(label))
            .child(div().flex_1())
    }

    fn theme_control(&self, t: &Tokens, cx: &App) -> AnyElement {
        let preference = theme::preference(cx);
        let options = [ThemePreference::Dark, ThemePreference::Light, ThemePreference::System];
        let selected = options.iter().position(|option| *option == preference);
        let now = theme::appearance_from_window(cx.window_appearance()).as_str();
        let auto_tip: SharedString = format!("Follows {} · {now} right now", system_name()).into();
        self.control_row("gear-theme", "Theme", false, t)
            .on_mouse_move(self.hover_row(None, None))
            .child(seg("gear-theme-seg", &["Dark", "Light", "Auto"], selected, Some((2, auto_tip)), t, move |ix, _, cx| {
                theme::set_preference(options[ix], cx)
            }))
            .into_any_element()
    }

    fn text_size_control(&self, t: &Tokens, cx: &App) -> AnyElement {
        let size = text_size::current(cx);
        let button = |id: &'static str, icon: IconName, icon_size: f32, delta: f32| {
            let hover = t.surface_hover;
            div()
                .id(id)
                .role(accesskit::Role::Button)
                .aria_label(if delta < 0. { "Smaller text" } else { "Larger text" })
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .on_click(move |_, _, cx| text_size::step(delta, cx))
                .child(Icon::new(icon).size(px(icon_size)).text_color(t.text_secondary))
        };
        let stepper = div()
            .id("gear-text-size")
            .flex()
            .flex_none()
            .items_center()
            .border_1()
            .border_color(t.border_default)
            .rounded(px(6.))
            .managed_tooltip_aligned(Placement::Bottom, Align::End, |window, cx| {
                Tooltip::new(concat!(
                    crate::actions::secondary_name!(),
                    " + and ",
                    crate::actions::secondary_name!(),
                    " − work anywhere · ",
                    crate::actions::secondary_name!(),
                    " 0 resets"
                ))
                .build(window, cx)
            })
            .child(button("gear-text-smaller", IconName::Minus, 16., -1.))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(24.))
                    .px(px(8.))
                    .border_l_1()
                    .border_r_1()
                    .border_color(t.border_subtle)
                    .text_size(px(12.5))
                    .text_color(t.text)
                    .child(format!("{size:.0}")),
            )
            .child(button("gear-text-larger", IconName::Plus, 15., 1.));
        self.control_row("gear-text-size-row", "Text size", false, t)
            .on_mouse_move(self.hover_row(None, None))
            .child(stepper)
            .into_any_element()
    }

    fn permission_control(&self, t: &Tokens, cx: &App) -> AnyElement {
        let options = [Permission::Ask, Permission::AlwaysAllow];
        let current = tasks::default_permission(cx);
        let this = self.this.clone();
        self.control_row("gear-permission", "New tasks start in", false, t)
            .on_mouse_move(self.hover_row(None, None))
            .child(seg(
                "gear-permission-seg",
                &[Permission::Ask.label(), Permission::AlwaysAllow.label()],
                options.iter().position(|option| *option == current),
                None,
                t,
                move |ix, _, cx| {
                    ai::set_new_task_permission(options[ix], cx);
                    let _ = this.update(cx, |_, cx| cx.notify());
                },
            ))
            .into_any_element()
    }

    fn spend_control(&self, t: &Tokens, cx: &App) -> AnyElement {
        let spend = crate::spending::month_total(cx).map(|spent| spend_label(spent, None));
        self.control_row("gear-spend", "This month", false, t)
            .on_mouse_move(self.hover_row(None, None))
            .when_some(spend, |this, (label, used)| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(8.))
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).whitespace_nowrap().child(label))
                        .when_some(used, |this, used| {
                            this.child(
                                div()
                                    .flex_none()
                                    .w(px(60.))
                                    .h(px(4.))
                                    .rounded(px(2.))
                                    .bg(t.surface_active)
                                    .child(div().h_full().w(px(60. * used)).rounded(px(2.)).bg(if used >= 1. { t.red } else { t.blue })),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    /// The Layout › and Model for new tasks › rows: a value and a chevron.
    fn gear_control(&self, slot: usize, row: Row, t: &Tokens, cx: &App) -> AnyElement {
        let this = self.this.clone();
        match row.target.clone() {
            Some(Target::Sub(sub)) => {
                let selected = self.sub.is_some_and(|(open, _)| open == sub) || self.selected == slot;
                self.control_row("gear-layout", "Layout", selected, t)
                    .cursor_pointer()
                    .role(accesskit::Role::Button)
                    .aria_label("Layout")
                    .aria_selected(selected)
                    .on_mouse_move(self.hover_row(Some(slot), Some(sub)))
                    .on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.set_sub(Some(sub), NONE, window, cx));
                    })
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .child(div().text_size(px(12.)).text_color(t.text_muted).children(row.detail.clone()))
                            .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted)),
                    )
                    .into_any_element()
            }
            Some(Target::PickModel) => {
                let selected = picker::is_open(MODEL_KEY, cx) || self.selected == slot;
                let current = tasks::default_model(cx);
                let choice = current.as_ref().and_then(|id| tasks::model_choices(cx).into_iter().find(|choice| choice.id == *id));
                let name: SharedString = match (&choice, &current) {
                    (Some(choice), _) => short_name(&choice.name).to_string().into(),
                    (None, Some(id)) => id.rsplit('/').next().unwrap_or_default().to_string().into(),
                    (None, None) => "None".into(),
                };
                self.control_row("gear-model", "Model for new tasks", selected, t)
                    .relative()
                    .cursor_pointer()
                    .role(accesskit::Role::Button)
                    .aria_label(format!("Model for new tasks: {name}"))
                    .aria_selected(selected)
                    .on_mouse_move(self.hover_row(Some(slot), None))
                    .on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.pick_model(window, cx));
                    })
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .when_some(choice.as_ref().map(model_glyph), |this, glyph| this.child(glyph_element(glyph, t)))
                            .child(div().text_size(px(12.5)).text_color(t.text).whitespace_nowrap().child(name))
                            .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted)),
                    )
                    .child(picker::anchor(MODEL_KEY))
                    .into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    /// One of the popover's 28px items.
    fn gear_item(&self, slot: usize, row: Row, t: &Tokens) -> AnyElement {
        let this = self.this.clone();
        let target = row.target.clone();
        let accent_color = row.accent.map(|tone| match tone {
            updates::UpdatePillTone::Accent => t.blue,
            updates::UpdatePillTone::Ready => t.green,
            updates::UpdatePillTone::Warning => t.yellow,
        });
        let label_color = accent_color.unwrap_or(t.text);
        let glyph_el = match (row.glyph, accent_color) {
            (Glyph::Icon(icon, size), Some(color)) => Icon::new(icon).size(px(size)).text_color(color).into_any_element(),
            (glyph, _) => glyph_element(glyph, t),
        };
        div()
            .id(("gear-item", slot))
            .role(accesskit::Role::MenuItem)
            .aria_label(row.label.clone())
            .aria_selected(self.selected == slot)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(9.))
            .h(px(28.))
            .pl(px(10.))
            .pr(px(9.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(self.selected == slot, |this| this.bg(t.surface_active))
            .on_mouse_move(self.hover_row(Some(slot), None))
            .when_some(target, |this_row, target| {
                this_row.on_click(move |_, window, cx| {
                    let target = target.clone();
                    let _ = this.update(cx, |this, cx| this.run(target, window, cx));
                })
            })
            .child(glyph_el)
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .when(accent_color.is_some(), |this| this.font_weight(FontWeight::MEDIUM))
                    .text_color(label_color)
                    .whitespace_nowrap()
                    .child(row.label.clone()),
            )
            .when_some(row.detail.clone(), |this, detail| {
                this.child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(detail))
            })
            .child(div().flex_1())
            .when_some(row.keys.clone(), |this, keys| {
                this.child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(keys))
            })
            .when(row.external, |this| this.child(Icon::new(IconName::ExternalLink).size(px(13.)).text_color(t.text_muted)))
            .into_any_element()
    }
}

/// A section's title ("APPEARANCE").
fn gear_section(label: &'static str, t: &Tokens) -> Div {
    div().flex().flex_none().items_center().h(px(24.)).pt(px(8.)).pb(px(3.)).px(px(10.)).child(kit::section_label(label, t.text_muted))
}

/// A two-stroke chord as the design prints it: "Ctrl K S", the second
/// stroke's repeated modifier left out ("Ctrl K Ctrl S").
fn compact_chord(keys: &str) -> String {
    let mut words = keys.split(' ');
    let Some(first) = words.next() else {
        return String::new();
    };
    let modifier = ["Ctrl", "Alt", "Shift", "Cmd", "Super", "⌃", "⌥", "⇧", "⌘"].contains(&first);
    std::iter::once(first).chain(words.filter(|word| !(modifier && *word == first))).collect::<Vec<_>>().join(" ")
}

fn gear_separator(t: &Tokens) -> Div {
    div().flex_none().py(px(4.)).px(px(6.)).child(div().h(px(1.)).bg(t.surface_active))
}

/// A row's mark, in the secondary ink; room for one when blank.
fn glyph_element(glyph: Glyph, t: &Tokens) -> AnyElement {
    match glyph {
        Glyph::None => div().into_any_element(),
        Glyph::Blank => div().flex_none().w(px(14.)).into_any_element(),
        Glyph::Icon(icon, size) => Icon::new(icon).size(px(size)).text_color(t.text_secondary).into_any_element(),
        Glyph::Logo(path, size) => Icon::default().path(path).size(px(size)).text_color(t.text_secondary).into_any_element(),
        Glyph::Role(role) => kit::role_icon(role, 14., t).into_any_element(),
        Glyph::File(name) => file_icon(std::path::Path::new(name), t.text_secondary, t).size(px(14.)).into_any_element(),
    }
}

/// The popover's segmented control: its options, the selected one lifted;
/// `tip` hovers over one option.
fn seg(
    id: &'static str,
    options: &[&'static str],
    selected: Option<usize>,
    tip: Option<(usize, SharedString)>,
    t: &Tokens,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let on_select = Rc::new(on_select);
    div().id(id).flex().flex_none().items_center().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.surface_subtle).children(
        options.iter().enumerate().map(|(ix, label)| {
            let on = selected == Some(ix);
            let on_select = on_select.clone();
            let hover = t.surface_hover;
            div()
                .id((id, ix))
                .role(accesskit::Role::RadioButton)
                .aria_label(*label)
                .aria_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False })
                .flex()
                .flex_none()
                .items_center()
                .py(px(3.))
                .px(px(10.))
                .rounded(px(5.))
                .text_size(px(12.))
                .whitespace_nowrap()
                .cursor_pointer()
                .when(on, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!on, |this| this.text_color(t.text_secondary).hover(move |this| this.bg(hover)))
                .when_some(tip.clone().filter(|(at, _)| *at == ix), |this, (_, tip)| {
                    this.managed_tooltip_aligned(Placement::Bottom, Align::End, move |window, cx| {
                        Tooltip::new(tip.clone()).build(window, cx)
                    })
                })
                .on_click(move |_, window, cx| on_select(ix, window, cx))
                .child(*label)
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn the_spend_reads_against_the_budget_and_the_bar_stops_full() {
        let (label, used) = spend_label(12.4, Some(50.));
        assert_eq!(label, "$12.40 of $50");
        assert!((used.unwrap() - 0.248).abs() < 1e-6);
        assert_eq!(spend_label(80., Some(50.)).1, Some(1.));
        assert_eq!(spend_label(3., Some(12.5)).0, "$3.00 of $12.50");
        assert_eq!(spend_label(3., None), ("$3.00".to_string(), None));
        assert_eq!(spend_label(3., Some(0.)).1, None);
    }

    #[test]
    fn layout_is_default_until_a_pane_moves() {
        assert_eq!(layout_name(CodeLayout::default()), "Default");
        assert_eq!(layout_name(CodeLayout { agents_left: true, ..CodeLayout::default() }), "Custom");
    }

    #[test]
    fn a_chord_drops_its_repeated_modifier() {
        assert_eq!(compact_chord("Ctrl K Ctrl S"), "Ctrl K S");
        assert_eq!(compact_chord("Ctrl ,"), "Ctrl ,");
        assert_eq!(compact_chord("⌘K ⌘S"), "⌘K ⌘S");
        assert_eq!(spend_label(-0.0001, None).0, "$0.00");
    }
}
