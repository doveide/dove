//! Settings-page-specific row glue: [`setting_row`], [`project_default_row`],
//! [`page_header`], [`changed_dot`], [`project_tag`], and [`provenance_tag`].
//!
//! All UI controls (`Toggle`, `Checkbox`, `Select`, `Stepper`, `TextField`,
//! `ChipsField`, `Card`, `Section`, `Btn`, `Link`, `Segmented`) live in
//! [`crate::kit`].

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::{
    kit::{self, Color, DynamicSpacing, OnPick, RadiusScale, TextScale},
    settings::{
        registry::Control,
        store::{self, RowCx, Scope},
    },
    theme::{Tokens, tokens, with_alpha},
};

const ROW_PAD_Y: f32 = 11.;
const ROW_PAD_X: f32 = 14.;
const ROW_GAP: f32 = 16.;

/// The project's folder name, for `"<project> only"` labels.
pub fn project_name(root: &std::path::Path) -> SharedString {
    root.file_name().map_or_else(|| root.to_string_lossy().to_string(), |name| name.to_string_lossy().to_string()).into()
}

/// The blue "changed" dot.
pub fn changed_dot(t: &Tokens) -> Div {
    kit::dot(Color::Info.resolve(t))
}

/// A page's header: its title (with what follows it, like the "dove only"
/// tag), the "Changed from default" legend at the right, and the subtitle.
pub fn page_header(title: impl Into<SharedString>, after: Option<AnyElement>, subtitle: impl Into<SharedString>, t: &Tokens) -> Div {
    let subtitle: SharedString = subtitle.into();
    let plain = subtitle.is_empty();
    div()
        .flex()
        .flex_col()
        .gap(DynamicSpacing::Base06.of(t))
        .w_full()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(10.))
                .w_full()
                .child(
                    div()
                        .text_size(TextScale::Title.of(t))
                        .line_height(TextScale::Title.line_height(t.density))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Color::Default.resolve(t))
                        .child(title.into()),
                )
                .children(after)
                .child(div().flex_1())
                .when(!plain, |this| {
                    this.child(
                        div().flex().items_center().gap(DynamicSpacing::Base06.of(t)).child(changed_dot(t)).child(
                            div()
                                .text_size(TextScale::Sm.of(t))
                                .line_height(px(14.))
                                .text_color(Color::Muted.resolve(t))
                                .child("Changed from default"),
                        ),
                    )
                }),
        )
        .when(!plain, |this| {
            this.child(div().text_size(TextScale::Md.of(t)).line_height(px(19.)).text_color(Color::Muted.resolve(t)).child(subtitle))
        })
}

/// The yellow project tag ("dove only", "dove: 300 ms").
pub fn project_tag(text: impl Into<SharedString>, t: &Tokens) -> Div {
    let yellow = Color::Yellow.resolve(t);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(DynamicSpacing::Base04.of(t))
        .px(DynamicSpacing::Base06.of(t))
        .py(px(1.))
        .rounded(RadiusScale::Xs.of(t))
        .bg(with_alpha(yellow, 0x1f))
        .child(Icon::new(IconName::FolderOpen).size(px(14.)).text_color(yellow))
        .child(div().text_size(TextScale::Sm.of(t)).line_height(px(13.)).text_color(yellow).child(text.into()))
}

/// An override provenance badge ("CLI --config", "OS: macos", "[rust]") with a
/// tooltip naming the exact config file that set the effective value.
pub fn provenance_tag(id: ElementId, scope: &dove_config::LayerScope, t: &Tokens) -> Stateful<Div> {
    let (accent, text) = match scope {
        dove_config::LayerScope::CliOverlay(_) | dove_config::LayerScope::Profile { .. } => (Color::Info.resolve(t), scope.badge()),
        dove_config::LayerScope::Os { .. } | dove_config::LayerScope::Language { .. } => (Color::Secondary.resolve(t), scope.badge()),
        _ => (Color::Muted.resolve(t), scope.badge()),
    };
    let tip = match scope.path() {
        Some(path) => format!("Set by {} ({})", scope.badge(), path.display()),
        None => format!("Set by {}", scope.badge()),
    };
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .px(DynamicSpacing::Base06.of(t))
        .py(px(1.))
        .rounded(RadiusScale::Xs.of(t))
        .bg(with_alpha(accent, 0x1a))
        .child(div().text_size(TextScale::Sm.of(t)).line_height(px(13.)).text_color(accent).child(text))
        .tooltip(move |window, cx| reset_tooltip(tip.clone(), window, cx))
}

/// The control of `row`'s setting in its scope, delegating directly to
/// [`crate::kit`].
pub fn control(row: &RowCx, window: &mut Window, cx: &mut App) -> (Option<AnyElement>, Option<String>) {
    let t = tokens(cx);
    let setting = row.setting;
    let scope_key = match &row.scope {
        Scope::User => "user".to_string(),
        Scope::Project(root) => root.to_string_lossy().to_string(),
    };
    let key: SharedString = format!("{}@{scope_key}", setting.id).into();
    let pick = {
        let scope = row.scope.clone();
        let root = row.root.clone();
        Rc::new(move |value: Value, only_project: bool, _: &mut Window, cx: &mut App| {
            let scope = match (&root, only_project) {
                (Some(root), true) => Scope::Project(root.clone()),
                _ => scope.clone(),
            };
            store::set(setting.id, &scope, Some(value), cx);
        }) as OnPick
    };
    match setting.control {
        Control::Toggle => {
            let on = row.value.as_bool().unwrap_or(false);
            let scope = row.scope.clone();
            (
                Some(
                    kit::toggle(ElementId::Name(format!("toggle-{key}").into()), on, &t, move |on, _, cx| {
                        store::set(setting.id, &scope, Some(Value::Bool(on)), cx)
                    })
                    .aria_label(setting.label)
                    .into_any_element(),
                ),
                None,
            )
        }
        Control::Select(choices) => {
            let project = row.root.as_deref().filter(|_| setting.project && row.scope == Scope::User).map(project_name);
            (Some(kit::select(key, choices, &row.value, project, &t, cx, pick)), None)
        }
        Control::Segmented(choices) => (Some(kit::segmented_choices(key, choices, &row.value, &t, pick)), None),
        Control::Number { .. } => {
            let field = kit::stepper_field(ElementId::Name(format!("stepper-field-{key}").into()), setting, row.scope.clone(), window, cx);
            let (element, error) = kit::stepper(key, &field, &row.value, setting, row.scope.clone(), window, cx);
            (Some(element), error)
        }
        Control::Chips { add } => {
            let base = match &row.scope {
                Scope::User => store::own(setting.id, &Scope::User).unwrap_or_else(|| setting.default.value()),
                Scope::Project(_) if setting.adds => store::own(setting.id, &row.scope).unwrap_or(Value::Array(Vec::new())),
                Scope::Project(_) => store::own(setting.id, &row.scope)
                    .or_else(|| store::own(setting.id, &Scope::User))
                    .unwrap_or_else(|| setting.default.value()),
            };
            let items: Vec<String> = base
                .as_array()
                .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let scope = row.scope.clone();
            let on_change = Rc::new(move |items: Vec<String>, _: &mut Window, cx: &mut App| {
                store::set(setting.id, &scope, Some(Value::from(items)), cx)
            });
            (Some(kit::chips(key, &items, add, window, cx, on_change)), None)
        }
        Control::Text { placeholder } => {
            (Some(kit::text_field(ElementId::Name(format!("text-{key}").into()), row, placeholder, window, cx)), None)
        }
        Control::Custom(render) => (Some(render(row, window, cx)), None),
        Control::Block(_) | Control::Header(_) | Control::Note(_) | Control::NoteWith(_) => (None, None),
    }
}

fn reset_tooltip(back_to: String, window: &mut Window, cx: &mut App) -> AnyView {
    Tooltip::element(move |_, cx| {
        let t = tokens(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .child(div().text_size(TextScale::Base.of(&t)).text_color(Color::Default.resolve(&t)).child("Back to the default"))
            .child(div().text_size(TextScale::Sm.of(&t)).text_color(Color::Muted.resolve(&t)).child(back_to.clone()))
    })
    .build(window, cx)
}

/// One registry setting as the standard row.
pub fn setting_row(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    match row.setting.control {
        Control::Header(render) if row.in_search => {
            return div().w_full().px(px(ROW_PAD_X)).py(px(ROW_PAD_Y)).child(render(row, window, cx)).into_any_element();
        }
        Control::Block(render) | Control::Header(render) => return render(row, window, cx),
        Control::Note(text) => return kit::note(text, &tokens(cx)).into_any_element(),
        Control::NoteWith(text) => {
            return text(cx).map_or_else(|| div().into_any_element(), |text| kit::note(text, &tokens(cx)).into_any_element());
        }
        _ => {}
    }
    let t = tokens(cx);
    let setting = row.setting;
    let group: SharedString = format!("row-{}", setting.id).into();
    let waiting = setting.restart.is_some() && store::awaiting_restart(row.root.as_deref()).iter().any(|waiting| waiting.id == setting.id);
    if let (Scope::Project(_), Some(render)) = (&row.scope, setting.project_row) {
        return render(row, window, cx);
    }
    if let Scope::Project(_) = &row.scope
        && !row.changed
        && setting.has_value()
    {
        return project_default_row(row, cx);
    }
    let (control, error) = control(row, window, cx);
    let marker = row
        .root
        .as_deref()
        .filter(|_| row.scope == Scope::User)
        .filter(|_| setting.project)
        .and_then(|root| {
            let name = project_name(root);
            match store::own(setting.id, &Scope::Project(root.to_path_buf())) {
                Some(value) => {
                    let said = match &value {
                        Value::Array(items) if setting.adds => format!("+{}", items.len()),
                        value => setting.describe(value),
                    };
                    Some(format!("{name}: {said}"))
                }
                None => setting.marker.and_then(|marker| marker(row)).map(|said| format!("{name}: {said}")),
            }
        })
        .map(|text| project_tag(text, &t));
    let reset = row.changed.then(|| {
        let scope = row.scope.clone();
        let back_to = match &row.scope {
            Scope::User => format!("Default: {}", setting.describe(&setting.default.value())),
            Scope::Project(_) => format!("Everywhere: {}", setting.describe(&store::value(setting.id, None))),
        };
        kit::link(ElementId::Name(format!("reset-{}", setting.id).into()), "Reset", 11.5, &t, move |_, cx| {
            store::set(setting.id, &scope, None, cx)
        })
        .invisible()
        .group_hover(group.clone(), |this| this.visible())
        .tooltip(move |window, cx| reset_tooltip(back_to.clone(), window, cx))
    });
    let provenance_badge = matches!(
        row.provenance,
        dove_config::LayerScope::CliOverlay(_) | dove_config::LayerScope::Os { .. } | dove_config::LayerScope::Language { .. }
    )
    .then(|| provenance_tag(ElementId::Name(format!("prov-{}", setting.id).into()), &row.provenance, &t));
    let label_line = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(DynamicSpacing::Base06.of(&t))
        .when(row.changed, |this| this.child(changed_dot(&t)))
        .when_some(setting.icon, |this, icon| this.child(Icon::new(icon).size(px(13.)).text_color(Color::Secondary.resolve(&t))))
        .child(kit::label(setting.label, &t))
        .children(provenance_badge)
        .children(marker)
        .children(reset);
    let error_line = error.map(|error| {
        div()
            .flex()
            .items_center()
            .gap(DynamicSpacing::Base06.of(&t))
            .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(Color::Danger.resolve(&t)))
            .child(div().text_size(TextScale::Base.of(&t)).line_height(px(15.)).text_color(Color::Danger.resolve(&t)).child(error))
            .into_any_element()
    });
    let under: Option<AnyElement> = if waiting {
        Some(
            div()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base04.of(&t))
                .child(Icon::new(IconName::Check).size(px(13.)).text_color(Color::Green.resolve(&t)))
                .child(div().text_size(TextScale::Base.of(&t)).line_height(px(15.)).text_color(Color::Green.resolve(&t)).child("Saved"))
                .into_any_element(),
        )
    } else if let (Scope::Project(_), true) = (&row.scope, row.changed) {
        let everywhere = store::value(setting.id, None);
        let scope = row.scope.clone();
        Some(
            div()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base08.of(&t))
                .child(
                    div()
                        .text_size(TextScale::Base.of(&t))
                        .line_height(px(15.))
                        .text_color(Color::Muted.resolve(&t))
                        .child(format!("Everywhere else: {}", setting.describe(&everywhere))),
                )
                .child(kit::link(ElementId::Name(format!("use-that-{}", setting.id).into()), "Use that", 12., &t, move |_, cx| {
                    store::set(setting.id, &scope, None, cx)
                }))
                .into_any_element(),
        )
    } else if row.in_search {
        let text = match (setting.section.is_empty(), setting.description.is_empty()) {
            (false, false) => format!("{} \u{b7} {}", setting.section, setting.description),
            (false, true) => setting.section.to_string(),
            (true, _) => setting.description.to_string(),
        };
        (!text.is_empty()).then(|| kit::description(text, &t).truncate().into_any_element())
    } else {
        (!setting.description.is_empty()).then(|| kit::description(setting.description, &t).into_any_element())
    };
    let below = setting.below.and_then(|below| below(row, cx));
    row_shell(div().child(label_line).children(under).children(below).children(error_line), control)
        .id(ElementId::Name(group.clone()))
        .group(group)
        .into_any_element()
}

fn row_shell(text: Div, control: Option<AnyElement>) -> Stateful<Div> {
    div()
        .id("row")
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(ROW_GAP))
        .w_full()
        .px(px(ROW_PAD_X))
        .py(px(ROW_PAD_Y))
        .child(text.flex_1().min_w(px(140.)).flex().flex_col().gap(px(3.)))
        .children(control)
}

/// In a project's scope, a setting the project doesn't set: dimmed, saying
/// what applies, with "Change for <project>" when a project may set it.
pub fn project_default_row(row: &RowCx, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let setting = row.setting;
    let Scope::Project(root) = &row.scope else {
        return div().into_any_element();
    };
    let name = project_name(root);
    let everywhere = store::value(setting.id, None);
    let text = if setting.project {
        format!("Same as everywhere: {}", setting.describe(&everywhere).to_lowercase())
    } else {
        "The same in every project".to_string()
    };
    let root = root.clone();
    row_shell(
        div().opacity(0.5).child(kit::label(setting.label, &t)).child(kit::description(text, &t)),
        setting.project.then(|| {
            div()
                .id(ElementId::Name(format!("change-for-wrap-{}", setting.id).into()))
                .opacity(0.5)
                .hover(|this| this.opacity(1.))
                .child(kit::outline_button(
                    ElementId::Name(format!("change-for-{}", setting.id).into()),
                    format!("Change for {name}"),
                    &t,
                    move |_, cx| store::set(setting.id, &Scope::Project(root.clone()), Some(everywhere.clone()), cx),
                ))
                .into_any_element()
        }),
    )
    .into_any_element()
}
