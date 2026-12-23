//! In-app Component Preview (Storybook) for Dove's canonical `kit/` design
//! system.
//!
//! Open via the `dove::OpenComponentPreview` action, the Command Palette
//! (`Developer: Component Preview`), or Settings › Appearance.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{
        Banner, Btn, Card, CheckState, Checkbox, Color, Dialog, DynamicSpacing, ElevationIndex, IconBtn, Link, RadiusScale, Section,
        Segmented, Select, SelectOption, SettingRow, StepState, Stepper, Tabs, TextScale, Toggle, Tone, UiDensity, avatar, chips, count,
        dot, kbd, keys, ring, scrim, section_label, spinner, steps, tag, text_field_box,
    },
    theme::{self, Tokens, tokens},
};

pub const PANEL_NAME: &str = "dove.kit.preview";

/// Readiness status of a catalogued component.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentStatus {
    Live,
    // Kept as part of the public preview lifecycle API for upcoming primitives.
    #[allow(dead_code)]
    WorkInProgress,
    // Kept as part of the public preview lifecycle API for retiring primitives.
    #[allow(dead_code)]
    Deprecated,
}

impl ComponentStatus {
    pub fn label(self) -> &'static str {
        match self {
            ComponentStatus::Live => "Live",
            ComponentStatus::WorkInProgress => "WIP",
            ComponentStatus::Deprecated => "Deprecated",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            ComponentStatus::Live => Tone::Good,
            ComponentStatus::WorkInProgress => Tone::Needs,
            ComponentStatus::Deprecated => Tone::Neutral,
        }
    }
}

/// Metadata for one registered component specimen in the Component Preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComponentEntry {
    pub id: &'static str,
    pub name: &'static str,
    pub group: &'static str,
    pub status: ComponentStatus,
    pub description: &'static str,
}

/// Canonical catalogue of every `kit/` primitive and design-token foundation.
const CATALOG: &[ComponentEntry] = &[
    // Foundations
    ComponentEntry {
        id: "colors",
        name: "Semantic Color Palette",
        group: "Foundations",
        status: ComponentStatus::Live,
        description: "All semantic Color roles resolved from the active theme Tokens.",
    },
    ComponentEntry {
        id: "elevation",
        name: "Elevation Tiers",
        group: "Foundations",
        status: ComponentStatus::Live,
        description: "Surface depth progression from Background through ModalSurface.",
    },
    ComponentEntry {
        id: "scales",
        name: "Typography & DynamicSpacing Scale",
        group: "Foundations",
        status: ComponentStatus::Live,
        description: "Density-responsive TextScale, DynamicSpacing, and RadiusScale ramps.",
    },
    // Controls
    ComponentEntry {
        id: "btn",
        name: "Btn",
        group: "Controls",
        status: ComponentStatus::Live,
        description: "Primary, outline, soft, ghost, and danger buttons across sizes.",
    },
    ComponentEntry {
        id: "icon_btn",
        name: "IconBtn",
        group: "Controls",
        status: ComponentStatus::Live,
        description: "Square icon-only toolbar and header actions with tooltips.",
    },
    ComponentEntry {
        id: "segmented",
        name: "Segmented",
        group: "Controls",
        status: ComponentStatus::Live,
        description: "Spring-animated segmented view and mode switchers.",
    },
    ComponentEntry {
        id: "toggle",
        name: "Toggle",
        group: "Controls",
        status: ComponentStatus::Live,
        description: "Accessible animated switch control with spring knob.",
    },
    ComponentEntry {
        id: "checkbox",
        name: "Checkbox",
        group: "Controls",
        status: ComponentStatus::Live,
        description: "Binary and tri-state (Indeterminate) accessible checkboxes.",
    },
    ComponentEntry {
        id: "select",
        name: "Select",
        group: "Controls",
        status: ComponentStatus::Live,
        description: "Anchored dropdown select backed by shared Popup state.",
    },
    ComponentEntry {
        id: "stepper",
        name: "Stepper",
        group: "Controls",
        status: ComponentStatus::Live,
        description: "Numeric stepper with bounds, step increments, and units.",
    },
    ComponentEntry {
        id: "link",
        name: "Link",
        group: "Controls",
        status: ComponentStatus::Live,
        description: "Inline semantic action links with keyboard focus and underline hover.",
    },
    // Inputs
    ComponentEntry {
        id: "text_field",
        name: "TextField",
        group: "Inputs",
        status: ComponentStatus::Live,
        description: "Single-line text field shell styled with semantic input tokens.",
    },
    ComponentEntry {
        id: "chips_field",
        name: "ChipsField",
        group: "Inputs",
        status: ComponentStatus::Live,
        description: "Editable token list with inline Add input and removable chips.",
    },
    // Navigation & Layout
    ComponentEntry {
        id: "tabs",
        name: "Tabs",
        group: "Navigation",
        status: ComponentStatus::Live,
        description: "Horizontal tab strip with underline indicator, icons, and badges.",
    },
    ComponentEntry {
        id: "card",
        name: "Card",
        group: "Layout & Surfaces",
        status: ComponentStatus::Live,
        description: "Ruled surface cards, sections, and standard SettingRow layouts.",
    },
    // Feedback & Overlays
    ComponentEntry {
        id: "banner",
        name: "Banner",
        group: "Feedback",
        status: ComponentStatus::Live,
        description: "Tinted status banners for Info, Warning, Danger, and Success.",
    },
    ComponentEntry {
        id: "badges",
        name: "Badge / Tag / Kbd / Count",
        group: "Feedback",
        status: ComponentStatus::Live,
        description: "Inline counts, tinted tags, status dots, keycaps, avatars, and step bars.",
    },
    ComponentEntry {
        id: "spinner",
        name: "Spinner / Ring",
        group: "Feedback",
        status: ComponentStatus::Live,
        description: "Indeterminate loading spinners and progress rings.",
    },
    ComponentEntry {
        id: "dialog",
        name: "Dialog",
        group: "Overlays",
        status: ComponentStatus::Live,
        description: "Modal dialog shell with scrim, header, body, and footer actions.",
    },
    ComponentEntry {
        id: "menu",
        name: "Menu",
        group: "Overlays",
        status: ComponentStatus::Live,
        description: "Elevated context and dropdown menu surface using ElevationIndex.",
    },
];

/// Return the canonical registry of all `kit/` primitives and foundations.
pub fn catalog() -> &'static [ComponentEntry] {
    CATALOG
}

const GROUPS: &[&str] = &["Foundations", "Controls", "Inputs", "Navigation", "Layout & Surfaces", "Feedback", "Overlays"];

/// Live workspace panel displaying every `kit/` primitive with interactive
/// state, live theme switching, and live `UiDensity` switching.
pub struct ComponentPreviewPanel {
    focus_handle: FocusHandle,
    search: Entity<InputState>,
    sample_input: Entity<InputState>,
    selected_id: &'static str,
    // Interactive specimen state.
    btn_clicks: usize,
    segmented_ix: usize,
    tabs_ix: usize,
    toggle_primary: bool,
    toggle_small: bool,
    check_binary: bool,
    check_tri: CheckState,
    select_ix: usize,
    stepper_value: f64,
    chips_items: Vec<String>,
    dialog_open: bool,
    link_clicks: usize,
    _subscriptions: Vec<Subscription>,
}

impl ComponentPreviewPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter components…"));
        let sample_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("Type something…");
            state.set_value("cargo test --workspace", window, cx);
            state
        });
        let sub = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            focus_handle: cx.focus_handle(),
            search,
            sample_input,
            selected_id: catalog()[0].id,
            btn_clicks: 0,
            segmented_ix: 0,
            tabs_ix: 0,
            toggle_primary: true,
            toggle_small: false,
            check_binary: true,
            check_tri: CheckState::Indeterminate,
            select_ix: 1,
            stepper_value: 24.,
            chips_items: vec!["rust".into(), "gpui".into(), "design-system".into()],
            dialog_open: false,
            link_clicks: 0,
            _subscriptions: vec![sub],
        }
    }

    fn selected_entry(&self) -> &'static ComponentEntry {
        catalog().iter().find(|entry| entry.id == self.selected_id).unwrap_or(&catalog()[0])
    }

    fn render_toolbar(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let themes = theme::loaded_themes(cx);
        let active_key = theme::active_theme(cx);
        let active_ix = themes.iter().position(|spec| spec.key == active_key).unwrap_or(0);
        let theme_options: Vec<SelectOption> = themes
            .iter()
            .map(|spec| SelectOption::new(spec.name.clone()).detail(if spec.key.is_dark() { "Dark" } else { "Light" }))
            .collect();
        let theme_ids: Vec<String> = themes.iter().map(|spec| spec.key.id.clone()).collect();
        let theme_ids_prev = theme_ids.clone();
        let theme_ids_next = theme_ids.clone();
        let theme_count = theme_ids.len();

        let density_ix = UiDensity::ALL.iter().position(|&d| d == UiDensity::current(cx)).unwrap_or(1);
        let accent_icon = Color::Accent.hsla(cx);

        h_flex()
            .flex_none()
            .w_full()
            .items_center()
            .justify_between()
            .gap(DynamicSpacing::Base12.of(t))
            .px(DynamicSpacing::Base16.of(t))
            .py(DynamicSpacing::Base08.of(t))
            .bg(ElevationIndex::EditorSurface.bg(t))
            .border_b_1()
            .border_color(Color::BorderSubtle.resolve(t))
            .child(
                h_flex()
                    .items_center()
                    .gap(DynamicSpacing::Base08.of(t))
                    .child(Icon::new(IconName::Shapes).size(px(15.)).text_color(accent_icon))
                    .child(
                        div()
                            .text_size(TextScale::Md.of(t))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(Color::Default.resolve(t))
                            .child("Component Preview"),
                    )
                    .child(count(format!("{}", catalog().len()), t)),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(DynamicSpacing::Base12.of(t))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(DynamicSpacing::Base04.of(t))
                            .child(div().text_size(TextScale::Sm.of(t)).text_color(Color::Muted.resolve(t)).child("Theme"))
                            .child(
                                IconBtn::new("preview-theme-prev", IconName::ChevronLeft)
                                    .size(24., 13.)
                                    .tooltip("Previous theme")
                                    .on_click(move |_, _, cx| {
                                        if theme_count > 0 {
                                            let prev = (active_ix + theme_count - 1) % theme_count;
                                            theme::select_theme_by_id(&theme_ids_prev[prev], cx);
                                        }
                                    }),
                            )
                            .child(Select::new("preview-theme-select", theme_options).selected(active_ix).on_select(move |ix, _, cx| {
                                if let Some(id) = theme_ids.get(ix) {
                                    theme::select_theme_by_id(id, cx);
                                }
                            }))
                            .child(
                                IconBtn::new("preview-theme-next", IconName::ChevronRight).size(24., 13.).tooltip("Next theme").on_click(
                                    move |_, _, cx| {
                                        if theme_count > 0 {
                                            let next = (active_ix + 1) % theme_count;
                                            theme::select_theme_by_id(&theme_ids_next[next], cx);
                                        }
                                    },
                                ),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(DynamicSpacing::Base06.of(t))
                            .child(div().text_size(TextScale::Sm.of(t)).text_color(Color::Muted.resolve(t)).child("Density"))
                            .child(
                                Segmented::new("preview-density")
                                    .name("UI Density")
                                    .item("Compact")
                                    .item("Default")
                                    .item("Comfortable")
                                    .selected(Some(density_ix))
                                    .on_select(|ix, _, cx| {
                                        if let Some(&density) = UiDensity::ALL.get(ix) {
                                            theme::set_density(density, cx);
                                        }
                                    }),
                            ),
                    ),
            )
    }

    fn render_sidebar(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let query = self.search.read(cx).value().trim().to_ascii_lowercase();
        let mut list = v_flex()
            .id("preview-sidebar-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(DynamicSpacing::Base08.of(t))
            .gap(DynamicSpacing::Base12.of(t));

        for &group in GROUPS {
            let entries: Vec<&ComponentEntry> = catalog()
                .iter()
                .filter(|entry| {
                    entry.group == group
                        && (query.is_empty()
                            || entry.name.to_ascii_lowercase().contains(&query)
                            || entry.group.to_ascii_lowercase().contains(&query)
                            || entry.description.to_ascii_lowercase().contains(&query))
                })
                .collect();
            if entries.is_empty() {
                continue;
            }
            let section_items = v_flex().gap(DynamicSpacing::Base02.of(t)).children(entries.into_iter().map(|entry| {
                let active = entry.id == self.selected_id;
                let id = entry.id;
                h_flex()
                    .id(ElementId::Name(format!("preview-nav-{id}").into()))
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(DynamicSpacing::Base06.of(t))
                    .px(DynamicSpacing::Base08.of(t))
                    .py(DynamicSpacing::Base06.of(t))
                    .rounded(RadiusScale::Md.of(t))
                    .cursor_pointer()
                    .when(active, |this| this.bg(Color::Selected.resolve(t)))
                    .when(!active, |this| this.hover(|this| this.bg(Color::Hover.resolve(t))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_id = id;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(TextScale::Base.of(t))
                            .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                            .text_color(if active { Color::Default.resolve(t) } else { Color::Secondary.resolve(t) })
                            .child(entry.name),
                    )
                    .child(tag(entry.status.label(), entry.status.tone(), t))
            }));
            list = list.child(
                v_flex()
                    .gap(DynamicSpacing::Base04.of(t))
                    .child(div().px(DynamicSpacing::Base08.of(t)).child(section_label(group, Color::Muted.resolve(t))))
                    .child(section_items),
            );
        }

        v_flex()
            .flex_none()
            .w(px(250.))
            .h_full()
            .bg(ElevationIndex::EditorSurface.bg(t))
            .border_r_1()
            .border_color(Color::BorderSubtle.resolve(t))
            .child(
                div().flex_none().p(DynamicSpacing::Base08.of(t)).border_b_1().border_color(Color::BorderSubtle.resolve(t)).child(
                    h_flex()
                        .w_full()
                        .h(px(28.))
                        .px(DynamicSpacing::Base08.of(t))
                        .gap(DynamicSpacing::Base06.of(t))
                        .rounded(RadiusScale::Md.of(t))
                        .bg(Color::Subtle.resolve(t))
                        .border_1()
                        .border_color(Color::BorderDefault.resolve(t))
                        .child(Icon::new(IconName::Search).size(px(13.)).text_color(Color::Muted.resolve(t)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.search).appearance(false).px_0().py_0().text_size(TextScale::Base.of(t))),
                        ),
                ),
            )
            .child(list)
    }

    fn render_specimen(&self, entry: &ComponentEntry, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match entry.id {
            "colors" => self.specimen_colors(t),
            "elevation" => self.specimen_elevation(t),
            "scales" => self.specimen_scales(t),
            "btn" => self.specimen_btn(t, cx),
            "icon_btn" => self.specimen_icon_btn(t, cx),
            "segmented" => self.specimen_segmented(t, cx),
            "toggle" => self.specimen_toggle(t, cx),
            "checkbox" => self.specimen_checkbox(t, cx),
            "select" => self.specimen_select(t, cx),
            "stepper" => self.specimen_stepper(t, cx),
            "link" => self.specimen_link(t, cx),
            "text_field" => self.specimen_text_field(t),
            "chips_field" => self.specimen_chips(t, window, cx),
            "tabs" => self.specimen_tabs(t, cx),
            "card" => self.specimen_card(t, cx),
            "banner" => self.specimen_banner(t),
            "badges" => self.specimen_badges(t),
            "spinner" => self.specimen_spinner(t),
            "dialog" => self.specimen_dialog(t, cx),
            "menu" => self.specimen_menu(t),
            _ => div().into_any_element(),
        }
    }

    fn specimen_colors(&self, t: &Tokens) -> AnyElement {
        let groups = ["Text & Ink", "Surfaces", "Borders", "Palette"];
        v_flex()
            .gap(DynamicSpacing::Base16.of(t))
            .children(groups.into_iter().map(|group| {
                let swatches = div().flex().flex_wrap().gap(DynamicSpacing::Base08.of(t)).children(
                    Color::ALL.iter().copied().filter(|c| c.group() == group).map(|role| {
                        let resolved = role.resolve(t);
                        h_flex()
                            .w(px(184.))
                            .items_center()
                            .gap(DynamicSpacing::Base08.of(t))
                            .p(DynamicSpacing::Base08.of(t))
                            .rounded(RadiusScale::Md.of(t))
                            .bg(Color::Card.resolve(t))
                            .border_1()
                            .border_color(Color::BorderSubtle.resolve(t))
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(24.))
                                    .rounded(RadiusScale::Sm.of(t))
                                    .bg(resolved)
                                    .border_1()
                                    .border_color(Color::BorderDefault.resolve(t)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(TextScale::Sm.of(t))
                                    .text_color(Color::Default.resolve(t))
                                    .child(role.name()),
                            )
                    }),
                );
                Section::new(group, swatches)
            }))
            .into_any_element()
    }

    fn specimen_elevation(&self, t: &Tokens) -> AnyElement {
        v_flex()
            .gap(DynamicSpacing::Base12.of(t))
            .children(ElevationIndex::ALL.iter().copied().enumerate().map(|(level, tier)| {
                let has_border = tier.border(t).is_some();
                let shadow_count = tier.shadows(t).len();
                tier.apply(
                    h_flex().w_full().items_center().justify_between().p(DynamicSpacing::Base16.of(t)).rounded(RadiusScale::Lg.of(t)),
                    t,
                )
                .child(
                    v_flex()
                        .gap(DynamicSpacing::Base02.of(t))
                        .child(
                            div()
                                .text_size(TextScale::Md.of(t))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(Color::Default.resolve(t))
                                .child(format!("Level {level} · {}", tier.name())),
                        )
                        .child(div().text_size(TextScale::Sm.of(t)).text_color(Color::Muted.resolve(t)).child(tier.description())),
                )
                .child(
                    h_flex()
                        .gap(DynamicSpacing::Base06.of(t))
                        .child(tag(if has_border { "1px border" } else { "No border" }, Tone::Neutral, t))
                        .child(tag(
                            if shadow_count > 0 { "Drop shadow" } else { "Flat" },
                            if shadow_count > 0 { Tone::Good } else { Tone::Neutral },
                            t,
                        )),
                )
            }))
            .into_any_element()
    }

    fn specimen_scales(&self, t: &Tokens) -> AnyElement {
        let density = t.density;
        let spacing_card = Card::new().rows(DynamicSpacing::ALL.iter().copied().map(|stop| {
            let px_val = f32::from(stop.px(density));
            h_flex()
                .w_full()
                .items_center()
                .gap(DynamicSpacing::Base12.of(t))
                .px(DynamicSpacing::Base12.of(t))
                .py(DynamicSpacing::Base06.of(t))
                .child(
                    div()
                        .w(px(72.))
                        .font_family(t.mono_font.clone())
                        .text_size(TextScale::MonoSm.of(t))
                        .text_color(Color::Secondary.resolve(t))
                        .child(stop.name()),
                )
                .child(div().w(px(px_val.max(2.))).h(px(10.)).rounded(RadiusScale::Xs.of(t)).bg(Color::Accent.resolve(t)))
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(TextScale::MonoSm.of(t))
                        .text_color(Color::Muted.resolve(t))
                        .child(format!("{px_val:.0} px · {:.3} rem", stop.rems(density).0)),
                )
                .into_any_element()
        }));

        let text_card = Card::new().rows(TextScale::ALL.iter().copied().map(|stop| {
            let size = stop.px(density);
            let lh = stop.line_height(density);
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(DynamicSpacing::Base12.of(t))
                .px(DynamicSpacing::Base12.of(t))
                .py(DynamicSpacing::Base08.of(t))
                .child(
                    div()
                        .when(stop.is_mono(), |this| this.font_family(t.mono_font.clone()))
                        .text_size(size)
                        .line_height(lh)
                        .text_color(Color::Default.resolve(t))
                        .child(format!("{} — The quick brown fox jumps over the lazy dog", stop.name())),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(t.mono_font.clone())
                        .text_size(TextScale::MonoSm.of(t))
                        .text_color(Color::Muted.resolve(t))
                        .child(format!("{:.1}px ({:.3}rem) / {:.0}px", f32::from(size), stop.size(density).0, f32::from(lh))),
                )
                .into_any_element()
        }));

        let radius_row = h_flex().flex_wrap().gap(DynamicSpacing::Base12.of(t)).children(RadiusScale::ALL.iter().copied().map(|stop| {
            let r = stop.px(density);
            v_flex()
                .items_center()
                .gap(DynamicSpacing::Base04.of(t))
                .child(div().size(px(44.)).rounded(r).bg(Color::Subtle.resolve(t)).border_1().border_color(Color::Accent.resolve(t)))
                .child(div().text_size(TextScale::Xs.of(t)).text_color(Color::Muted.resolve(t)).child(format!(
                    "{} ({:.2}rem)",
                    stop.name(),
                    stop.rems(density).0
                )))
        }));

        v_flex()
            .gap(DynamicSpacing::Base16.of(t))
            .child(Section::new(format!("DynamicSpacing ({})", density.label()), spacing_card))
            .child(Section::new(format!("TextScale ({})", density.label()), text_card))
            .child(Section::new(format!("RadiusScale ({})", density.label()), radius_row))
            .into_any_element()
    }

    fn specimen_btn(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let clicks = self.btn_clicks;
        let bump = || {
            cx.listener(|this, _, _, cx| {
                this.btn_clicks += 1;
                cx.notify();
            })
        };
        let variants = h_flex()
            .flex_wrap()
            .gap(DynamicSpacing::Base08.of(t))
            .child(Btn::new("spec-btn-primary", "Primary").primary().icon(IconName::Check).kbd("Ctrl Y").on_click(bump()))
            .child(Btn::new("spec-btn-outline", "Outline").outline().on_click(bump()))
            .child(Btn::new("spec-btn-soft", "Soft").soft().icon(IconName::Plus).on_click(bump()))
            .child(Btn::new("spec-btn-ghost", "Ghost").ghost().on_click(bump()))
            .child(Btn::new("spec-btn-danger", "Danger").danger().icon(IconName::Trash).on_click(bump()))
            .child(Btn::new("spec-btn-disabled", "Disabled").outline().disabled(true));

        let sizes = h_flex()
            .flex_wrap()
            .items_center()
            .gap(DynamicSpacing::Base08.of(t))
            .child(Btn::new("spec-btn-compact", "Compact").outline().compact().on_click(bump()))
            .child(Btn::new("spec-btn-small", "Small").outline().small().on_click(bump()))
            .child(Btn::new("spec-btn-med", "Medium").outline().on_click(bump()))
            .child(Btn::new("spec-btn-tall", "Tall").outline().tall().on_click(bump()))
            .child(Btn::new("spec-btn-large", "Large").primary().large().on_click(bump()));

        v_flex()
            .gap(DynamicSpacing::Base16.of(t))
            .child(Section::new("Variants", variants).note(format!("Interactive click count: {clicks}")))
            .child(Section::new("Sizes", sizes))
            .into_any_element()
    }

    fn specimen_icon_btn(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let bump = || {
            cx.listener(|this, _, _, cx| {
                this.btn_clicks += 1;
                cx.notify();
            })
        };
        Section::new(
            "IconBtn",
            h_flex()
                .gap(DynamicSpacing::Base08.of(t))
                .child(IconBtn::new("spec-icon-settings", IconName::Settings).tooltip("Settings").on_click(bump()))
                .child(IconBtn::new("spec-icon-plus", IconName::Plus).tooltip("New item").on_click(bump()))
                .child(
                    IconBtn::new("spec-icon-refresh", IconName::RefreshCw)
                        .color(Color::Accent.resolve(t))
                        .tooltip("Refresh")
                        .on_click(bump()),
                )
                .child(IconBtn::new("spec-icon-disabled", IconName::Trash).disabled(true).tooltip("Disabled")),
        )
        .note(format!("Interactive click count: {}", self.btn_clicks))
        .into_any_element()
    }

    fn specimen_segmented(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.segmented_ix;
        let entity = cx.entity().downgrade();
        let entity2 = cx.entity().downgrade();
        v_flex()
            .gap(DynamicSpacing::Base12.of(t))
            .child(Section::new(
                "Small",
                Segmented::new("spec-seg-small")
                    .name("Diff mode")
                    .item("Unified")
                    .item("Split")
                    .item("Inline")
                    .selected(Some(selected))
                    .on_select(move |ix, _, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.segmented_ix = ix;
                            cx.notify();
                        });
                    }),
            ))
            .child(Section::new(
                "Large",
                Segmented::new("spec-seg-large")
                    .large()
                    .name("Workspace view")
                    .item_with("Code", Some(IconName::FileCode), None, None)
                    .item_with("Agents", Some(IconName::Bot), Some(tag("2", Tone::Needs, t).into_any_element()), None)
                    .item_with("Changes", Some(IconName::GitCompare), Some(count("5", t).into_any_element()), None)
                    .selected(Some(selected))
                    .on_select(move |ix, _, cx| {
                        let _ = entity2.update(cx, |this, cx| {
                            this.segmented_ix = ix;
                            cx.notify();
                        });
                    }),
            ))
            .into_any_element()
    }

    fn specimen_toggle(&self, _t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let weak1 = cx.entity().downgrade();
        let weak2 = cx.entity().downgrade();
        Card::new()
            .row(
                SettingRow::new("Animated switch (Medium)")
                    .description(if self.toggle_primary { "Currently ON" } else { "Currently OFF" })
                    .control(Toggle::new("spec-toggle-primary", self.toggle_primary).label("Animated switch").on_toggle(
                        move |on, _, cx| {
                            let _ = weak1.update(cx, |this, cx| {
                                this.toggle_primary = on;
                                cx.notify();
                            });
                        },
                    )),
            )
            .row(
                SettingRow::new("Compact switch (Small)")
                    .description(if self.toggle_small { "Currently ON" } else { "Currently OFF" })
                    .control(Toggle::new("spec-toggle-small", self.toggle_small).small().label("Compact switch").on_toggle(
                        move |on, _, cx| {
                            let _ = weak2.update(cx, |this, cx| {
                                this.toggle_small = on;
                                cx.notify();
                            });
                        },
                    )),
            )
            .row(
                SettingRow::new("Disabled switch")
                    .description("Non-interactive disabled state")
                    .control(Toggle::new("spec-toggle-disabled", true).disabled(true)),
            )
            .into_any_element()
    }

    fn specimen_checkbox(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let weak1 = cx.entity().downgrade();
        let weak2 = cx.entity().downgrade();
        let tri = self.check_tri;
        v_flex()
            .gap(DynamicSpacing::Base12.of(t))
            .child(Checkbox::new("spec-check-binary").checked(self.check_binary).label("Binary checkbox").on_click(
                move |checked, _, cx| {
                    let _ = weak1.update(cx, |this, cx| {
                        this.check_binary = checked;
                        cx.notify();
                    });
                },
            ))
            .child(Checkbox::new("spec-check-tri").state(tri).label(format!("Tri-state checkbox ({tri:?})")).on_change(move |_, _, cx| {
                let _ = weak2.update(cx, |this, cx| {
                    this.check_tri = match this.check_tri {
                        CheckState::Unchecked => CheckState::Indeterminate,
                        CheckState::Indeterminate => CheckState::Checked,
                        CheckState::Checked => CheckState::Unchecked,
                    };
                    cx.notify();
                });
            }))
            .child(Checkbox::new("spec-check-disabled").checked(true).disabled(true).label("Disabled checkbox"))
            .into_any_element()
    }

    fn specimen_select(&self, _t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let options = vec![
            SelectOption::new("Ask every time")
                .description("Review every shell command before it runs.")
                .icon(IconName::ShieldCheck, Color::Green),
            SelectOption::new("Safe commands")
                .detail("Default")
                .description("Allow read-only commands automatically.")
                .icon(IconName::ShieldCheck, Color::Blue),
            SelectOption::new("Full autonomy").description("Run commands without prompting.").icon(IconName::TriangleAlert, Color::Yellow),
        ];
        Card::new()
            .row(SettingRow::new("Approval policy").description("Click to open the anchored Popup list.").control(
                Select::new("preview-select-demo", options).placeholder("Choose policy…").selected(self.select_ix).on_select(
                    move |ix, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.select_ix = ix;
                            cx.notify();
                        });
                    },
                ),
            ))
            .into_any_element()
    }

    fn specimen_stepper(&self, _t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        Card::new()
            .row(SettingRow::new("Auto-save delay").description("Bounded between 0 and 120 seconds in steps of 4.").control(
                Stepper::new("preview-stepper-demo", self.stepper_value).range(0., 120.).step(4.).unit("sec").on_change(
                    move |next, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.stepper_value = next;
                            cx.notify();
                        });
                    },
                ),
            ))
            .into_any_element()
    }

    fn specimen_link(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        h_flex()
            .gap(DynamicSpacing::Base12.of(t))
            .items_center()
            .child(Link::new("spec-link-active", "Open documentation").size(TextScale::Base.of(t)).on_click(move |_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.link_clicks += 1;
                    cx.notify();
                });
            }))
            .child(Link::new("spec-link-disabled", "Disabled link").disabled(true))
            .child(tag(format!("Clicks: {}", self.link_clicks), Tone::Neutral, t))
            .into_any_element()
    }

    fn specimen_text_field(&self, t: &Tokens) -> AnyElement {
        Card::new()
            .row(SettingRow::new("Build command").description("Single-line TextField shell.").control(text_field_box(
                &self.sample_input,
                Some(px(260.)),
                t,
            )))
            .into_any_element()
    }

    fn specimen_chips(&self, _t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let on_change = Rc::new(move |next: Vec<String>, _: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| {
                this.chips_items = next;
                cx.notify();
            });
        });
        Card::new()
            .row(SettingRow::new("Workspace tags").description("Click Add, type a tag, and press Enter.").control(chips(
                "preview-chips-demo",
                &self.chips_items,
                "tag name",
                window,
                cx,
                on_change,
            )))
            .into_any_element()
    }

    fn specimen_tabs(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let selected = self.tabs_ix;
        let tabs = Tabs::new("spec-tabs")
            .name("Preview tabs")
            .tab_with("Overview", Some(IconName::LayoutGrid), None)
            .tab_with("Activity", Some(IconName::Sparkles), Some("4".into()))
            .tab("Settings")
            .selected(selected)
            .on_select(move |ix, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.tabs_ix = ix;
                    cx.notify();
                });
            });
        v_flex()
            .gap(DynamicSpacing::Base12.of(t))
            .child(tabs)
            .child(
                div()
                    .p(DynamicSpacing::Base12.of(t))
                    .rounded(RadiusScale::Md.of(t))
                    .bg(Color::Subtle.resolve(t))
                    .text_size(TextScale::Base.of(t))
                    .text_color(Color::Secondary.resolve(t))
                    .child(format!("Active tab index: {selected}")),
            )
            .into_any_element()
    }

    fn specimen_card(&self, _t: &Tokens, _cx: &mut Context<Self>) -> AnyElement {
        Section::new(
            "Workspace defaults",
            Card::new()
                .elevation(ElevationIndex::Surface)
                .row(
                    SettingRow::new("Format on save")
                        .description("Runs the active language formatter automatically.")
                        .control(Toggle::new("spec-card-t1", true)),
                )
                .row(
                    SettingRow::new("Inline hints")
                        .description("Shows inferred types and parameter names.")
                        .control(Toggle::new("spec-card-t2", false)),
                ),
        )
        .note("Cards use ElevationIndex::Surface and divide rows with Color::BorderSubtle.")
        .into_any_element()
    }

    fn specimen_banner(&self, t: &Tokens) -> AnyElement {
        v_flex()
            .gap(DynamicSpacing::Base08.of(t))
            .child(Banner::info("Workspace indexed").icon(IconName::Info).body("All 1,420 files are ready for symbol search."))
            .child(Banner::success("Theme imported").body("Applied Gruvbox Dark with WCAG-checked contrast."))
            .child(
                Banner::warning("Restart required")
                    .body("Changing the graphics mode takes effect next launch.")
                    .trailing(Btn::new("spec-banner-restart", "Restart").outline().small()),
            )
            .child(
                Banner::danger("Connection lost")
                    .body("Could not reach the remote language server.")
                    .trailing(Btn::new("spec-banner-retry", "Retry").danger().small()),
            )
            .into_any_element()
    }

    fn specimen_badges(&self, t: &Tokens) -> AnyElement {
        v_flex()
            .gap(DynamicSpacing::Base12.of(t))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap(DynamicSpacing::Base08.of(t))
                    .child(count("12", t))
                    .child(tag("2 need you", Tone::Needs, t))
                    .child(tag("Passing", Tone::Good, t))
                    .child(dot(Color::Green.resolve(t)))
                    .child(dot(Color::Yellow.resolve(t)))
                    .child(dot(Color::Red.resolve(t)))
                    .child(kbd("Ctrl K", t))
                    .child(keys("Ctrl Shift P", None, t))
                    .child(avatar("D", Color::Accent.resolve(t), 22.)),
            )
            .child(steps(
                &[StepState::Done, StepState::Done, StepState::Active, StepState::Needs, StepState::Failed, StepState::Todo],
                22.,
                t,
            ))
            .into_any_element()
    }

    fn specimen_spinner(&self, t: &Tokens) -> AnyElement {
        h_flex()
            .items_center()
            .gap(DynamicSpacing::Base16.of(t))
            .child(spinner(16., Color::Accent.resolve(t)))
            .child(spinner(20., Color::Secondary.resolve(t)))
            .child(ring(22., 2.5, 0.25, Color::Accent.resolve(t), t))
            .child(ring(22., 2.5, 0.75, Color::Success.resolve(t), t))
            .into_any_element()
    }

    fn specimen_dialog(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let open_dialog = cx.listener(|this, _, _, cx| {
            this.dialog_open = true;
            cx.notify();
        });
        v_flex()
            .gap(DynamicSpacing::Base12.of(t))
            .child(
                h_flex()
                    .gap(DynamicSpacing::Base08.of(t))
                    .child(Btn::new("spec-dialog-open", "Open live modal preview").primary().on_click(open_dialog)),
            )
            .child(
                Dialog::new("spec-dialog-inline", "Reset workspace layout?")
                    .width(px(480.))
                    .subtitle("Restores default docks and panel widths without closing open files.")
                    .body(
                        div()
                            .text_size(TextScale::Base.of(t))
                            .text_color(Color::Secondary.resolve(t))
                            .child("All unsaved buffers stay open in the centre editor."),
                    )
                    .footer_leading(div().text_size(TextScale::Xs.of(t)).text_color(Color::Muted.resolve(t)).child("Non-destructive"))
                    .action(Btn::new("spec-dialog-inline-cancel", "Cancel").outline())
                    .action(Btn::new("spec-dialog-inline-ok", "Reset").primary()),
            )
            .into_any_element()
    }

    fn specimen_menu(&self, t: &Tokens) -> AnyElement {
        let items = [
            (IconName::Copy, "Copy path", Some("Ctrl Shift C")),
            (IconName::PencilLine, "Rename symbol", Some("F2")),
            (IconName::Trash, "Delete file", None),
        ];
        ElevationIndex::ElevatedSurface
            .apply(
                div()
                    .flex()
                    .flex_col()
                    .w(px(240.))
                    .p(DynamicSpacing::Base04.of(t))
                    .rounded(RadiusScale::Xl.of(t))
                    .gap(DynamicSpacing::Base02.of(t)),
                t,
            )
            .children(items.into_iter().enumerate().map(|(ix, (icon, label, shortcut))| {
                h_flex()
                    .id(("spec-menu-row", ix))
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(DynamicSpacing::Base08.of(t))
                    .py(DynamicSpacing::Base06.of(t))
                    .rounded(RadiusScale::Md.of(t))
                    .cursor_pointer()
                    .hover(|this| this.bg(Color::Hover.resolve(t)))
                    .child(
                        h_flex()
                            .gap(DynamicSpacing::Base08.of(t))
                            .child(Icon::new(icon).size(px(14.)).text_color(Color::Secondary.resolve(t)))
                            .child(div().text_size(TextScale::Base.of(t)).text_color(Color::Default.resolve(t)).child(label)),
                    )
                    .when_some(shortcut, |this, sc| this.child(keys(sc, None, t)))
            }))
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for ComponentPreviewPanel {}

impl Focusable for ComponentPreviewPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ComponentPreviewPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for ComponentPreviewPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Component Preview".into())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        h_flex().gap(px(7.)).child(Icon::new(IconName::Shapes).small()).child(div().min_w_0().truncate().child("Component Preview"))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

impl Render for ComponentPreviewPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let entry = self.selected_entry();
        let specimen = self.render_specimen(entry, &t, window, cx);
        let toolbar = self.render_toolbar(&t, cx);
        let sidebar = self.render_sidebar(&t, cx);
        let close_dialog = || {
            cx.listener(|this, _, _, cx| {
                this.dialog_open = false;
                cx.notify();
            })
        };

        div()
            .id("dove-component-preview")
            .relative()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .bg(ElevationIndex::Background.bg(&t))
            .child(toolbar)
            .child(
                h_flex().flex_1().min_h_0().w_full().child(sidebar).child(
                    v_flex()
                        .id("preview-canvas-scroll")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_y_scroll()
                        .p(DynamicSpacing::Base24.of(&t))
                        .gap(DynamicSpacing::Base16.of(&t))
                        .child(
                            v_flex()
                                .gap(DynamicSpacing::Base04.of(&t))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(DynamicSpacing::Base08.of(&t))
                                        .child(
                                            div()
                                                .text_size(TextScale::Title.of(&t))
                                                .line_height(TextScale::Title.line_height(t.density))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(Color::Default.resolve(&t))
                                                .child(entry.name),
                                        )
                                        .child(tag(entry.status.label(), entry.status.tone(), &t))
                                        .child(tag(entry.group, Tone::Neutral, &t)),
                                )
                                .child(div().text_size(TextScale::Md.of(&t)).text_color(Color::Muted.resolve(&t)).child(entry.description)),
                        )
                        .child(div().w_full().max_w(px(780.)).child(specimen)),
                ),
            )
            .when(self.dialog_open, |this| {
                this.child(
                    scrim("preview-modal-scrim", &t).on_click(close_dialog()).child(
                        div().id("preview-modal-stop").on_click(|_, _, cx| cx.stop_propagation()).child(
                            Dialog::new("preview-modal-dialog", "Live Modal Dialog")
                                .subtitle("Rendered with ElevationIndex::ModalSurface above Color::Scrim.")
                                .header_trailing(IconBtn::new("preview-modal-close", IconName::X).size(24., 14.).on_click(close_dialog()))
                                .body(
                                    div()
                                        .text_size(TextScale::Base.of(&t))
                                        .text_color(Color::Secondary.resolve(&t))
                                        .child("Click outside or press Done to dismiss this live preview."),
                                )
                                .action(Btn::new("preview-modal-done", "Done").primary().on_click(close_dialog())),
                        ),
                    ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::prelude::rust_2024::test;

    #[test]
    fn catalog_covers_all_required_kit_primitives() {
        let entries = catalog();
        assert!(entries.len() >= 20, "expected at least 20 catalog entries, found {}", entries.len());
        let mut seen = HashSet::new();
        for entry in entries {
            assert!(seen.insert(entry.id), "duplicate catalog id: {}", entry.id);
            assert!(!entry.name.trim().is_empty(), "empty name for {}", entry.id);
            assert!(!entry.group.trim().is_empty(), "empty group for {}", entry.id);
            assert!(!entry.description.trim().is_empty(), "empty description for {}", entry.id);
        }
        for required in [
            "btn",
            "icon_btn",
            "segmented",
            "toggle",
            "checkbox",
            "select",
            "stepper",
            "text_field",
            "chips_field",
            "card",
            "dialog",
            "banner",
            "link",
            "tabs",
            "badges",
            "spinner",
            "menu",
            "elevation",
            "colors",
            "scales",
        ] {
            assert!(seen.contains(required), "missing required Component Preview entry: {required}");
        }
    }

    #[test]
    fn overlapping_kits_deleted_and_zero_legacy_button_new_calls_remain() {
        fn collect_rs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }

        let crate_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(!crate_root.join("src/pages/settings/kit.rs").exists(), "pages/settings/kit.rs must be deleted");
        assert!(!crate_root.join("src/ai/sheet.rs").exists(), "ai/sheet.rs must be deleted");

        let mut files = Vec::new();
        collect_rs(&crate_root.join("src"), &mut files);
        let mut button_hits = Vec::new();
        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else { continue };
            let rel = file.strip_prefix(crate_root).unwrap_or(&file).to_string_lossy().replace('\\', "/");
            let mut in_test_mod = false;
            for (idx, line) in text.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.starts_with("#[cfg(test)]") {
                    in_test_mod = true;
                }
                if in_test_mod || trimmed.starts_with("//") {
                    continue;
                }
                if line.contains("Button::new(") || line.contains("component::button::Button") {
                    button_hits.push(format!("{rel}:{}: {trimmed}", idx + 1));
                }
            }
        }
        assert!(button_hits.is_empty(), "legacy gpui_kit Button::new calls found in crates/dove/src:\n{}", button_hits.join("\n"));
    }
}
