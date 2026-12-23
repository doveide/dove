//! The Settings page's row kit (frames "Settings · General" and the rows of
//! "Settings page · interactions"): section titles, cards of rows, and the
//! controls: toggle, select with described choices (and the confirm of a
//! risky one), segmented, number stepper with inline validation, chips with
//! Add, text field. [`setting_row`] draws one registry setting the standard
//! way: its label with the changed dot, the project marker and Reset on
//! hover, its description, and its control; every change saves at once.
//!
//! Controls keep what they need between frames themselves (the open list in
//! the [`Popup`] global, a stepper's field in keyed element state), so any
//! page can call them inside its own elements.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::kit::Control as _;

use crate::{
    settings::{
        registry::{Choice, Control, Hue, Setting, grouped},
        store::{self, RowCx, Scope},
    },
    theme::{Tokens, tokens, with_alpha},
};

/// A row's padding and the gap between its text and its control.
const ROW_PAD_Y: f32 = 11.;
const ROW_PAD_X: f32 = 14.;
const ROW_GAP: f32 = 16.;

/// The one list or confirm open on the page (at most one at a time).
#[derive(Default)]
pub struct Popup {
    /// The key of the open select.
    open: Option<SharedString>,
    /// The open list's row the keys or the pointer are on.
    highlight: Option<usize>,
    /// A risky choice waiting for its confirm: the select's key and the
    /// choice's index.
    confirm: Option<(SharedString, usize)>,
    /// The confirm's "Only in <project>" box.
    only_project: bool,
}

impl Global for Popup {}

impl Popup {
    /// Whether a list or a confirm is open.
    pub fn is_open(cx: &App) -> bool {
        cx.try_global::<Popup>().is_some_and(|popup| popup.open.is_some() || popup.confirm.is_some())
    }

    /// Close whatever is open.
    pub fn close(cx: &mut App) {
        cx.set_global(Popup::default());
        cx.refresh_windows();
    }

    fn get(cx: &App) -> (Option<SharedString>, Option<(SharedString, usize)>, bool) {
        cx.try_global::<Popup>().map(|popup| (popup.open.clone(), popup.confirm.clone(), popup.only_project)).unwrap_or_default()
    }

    fn highlight(cx: &App) -> Option<usize> {
        cx.try_global::<Popup>().and_then(|popup| popup.highlight)
    }

    fn set(open: Option<SharedString>, confirm: Option<(SharedString, usize)>, cx: &mut App) {
        cx.set_global(Popup { open, highlight: None, confirm, only_project: false });
        cx.refresh_windows();
    }

    /// Open `key`'s list with row `highlight` under the keys.
    fn open_list(key: SharedString, highlight: Option<usize>, cx: &mut App) {
        cx.set_global(Popup { open: Some(key), highlight, confirm: None, only_project: false });
        cx.refresh_windows();
    }

    fn set_highlight(highlight: usize, cx: &mut App) {
        if Popup::highlight(cx) != Some(highlight) {
            cx.update_default_global::<Popup, _>(|popup, _| popup.highlight = Some(highlight));
            cx.refresh_windows();
        }
    }
}

/// The row a key moves an open list's highlight to, of `len` rows (no
/// wrapping, like the system's lists); None for keys that don't move it.
fn moved_highlight(key: &str, highlight: Option<usize>, len: usize) -> Option<usize> {
    let last = len.checked_sub(1)?;
    Some(match (key, highlight) {
        ("down", Some(ix)) => (ix + 1).min(last),
        ("up", Some(ix)) => ix.saturating_sub(1),
        ("down" | "home" | "pageup", None) | ("home" | "pageup", _) => 0,
        ("up" | "end" | "pagedown", None) | ("end" | "pagedown", _) => last,
        _ => return None,
    })
}

/// A hue of a choice's icon.
pub fn hue(hue: Hue, t: &Tokens) -> Hsla {
    match hue {
        Hue::Green => t.green,
        Hue::Yellow => t.yellow,
        Hue::Red => t.red,
    }
}

/// The blue "changed" dot.
pub fn changed_dot(t: &Tokens) -> Div {
    div().flex_none().size(px(6.)).rounded_full().bg(t.blue)
}

/// A page's header: its title (with what follows it, like the "dove only"
/// tag), the "Changed from default" legend at the right, and the subtitle.
/// A page with no subtitle (About) has no legend either.
pub fn page_header(title: impl Into<SharedString>, after: Option<AnyElement>, subtitle: impl Into<SharedString>, t: &Tokens) -> Div {
    let subtitle: SharedString = subtitle.into();
    let plain = subtitle.is_empty();
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(10.))
                .w_full()
                .child(
                    div().text_size(px(20.)).line_height(px(24.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title.into()),
                )
                .children(after)
                .child(div().flex_1())
                .when(!plain, |this| {
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(changed_dot(t))
                            .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child("Changed from default")),
                    )
                }),
        )
        .when(!plain, |this| this.child(div().text_size(px(13.)).line_height(px(19.)).text_color(t.text_muted).child(subtitle)))
}

/// The yellow project tag ("📂 dove only", "📂 dove: 300 ms").
pub fn project_tag(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(with_alpha(t.yellow, 0x1f))
        .child(Icon::new(IconName::FolderOpen).size(px(14.)).text_color(t.yellow))
        .child(div().text_size(px(11.)).line_height(px(13.)).text_color(t.yellow).child(text.into()))
}

/// An override provenance badge ("CLI --config", "OS: macos", "[rust]") with a
/// tooltip naming the exact config file that set the effective value.
pub fn provenance_tag(id: ElementId, scope: &dove_config::LayerScope, t: &Tokens) -> Stateful<Div> {
    let (accent, text) = match scope {
        dove_config::LayerScope::CliOverlay(_) => (t.blue, scope.badge()),
        dove_config::LayerScope::Os { .. } | dove_config::LayerScope::Language { .. } => (t.text_secondary, scope.badge()),
        dove_config::LayerScope::Profile { .. } => (t.blue, scope.badge()),
        _ => (t.text_muted, scope.badge()),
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
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(with_alpha(accent, 0x1a))
        .child(div().text_size(px(11.)).line_height(px(13.)).text_color(accent).child(text))
        .tooltip(move |window, cx| reset_tooltip(tip.clone(), window, cx))
}

/// A group: its title over its card.
pub fn section(title: impl Into<SharedString>, card: impl IntoElement, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(
            div()
                .px(px(4.))
                .text_size(px(12.5))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_secondary)
                .child(title.into()),
        )
        .child(card)
}

/// A card of rows, each but the last ruled off from the next.
pub fn card(rows: Vec<AnyElement>, t: &Tokens) -> Div {
    let last = rows.len().saturating_sub(1);
    div().flex().flex_col().w_full().rounded(px(10.)).border_1().border_color(t.border_subtle).bg(t.card_bg).children(
        rows.into_iter()
            .enumerate()
            .map(|(ix, row)| div().w_full().when(ix < last, |cell| cell.border_b_1().border_color(t.border_subtle)).child(row)),
    )
}

/// A row: the text column (label line over its description lines) and the
/// control at the right.
pub fn row(text: impl IntoElement, control: Option<AnyElement>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(ROW_GAP))
        .w_full()
        .px(px(ROW_PAD_X))
        .py(px(ROW_PAD_Y))
        .child(div().flex_1().min_w_0().flex().flex_col().gap(px(3.)).child(text))
        .children(control)
}

/// A row's label (13px).
pub fn label(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child(text.into())
}

/// A row's description (12px, muted).
pub fn description(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_muted).child(text.into())
}

/// A plain row: label, optional description, control.
pub fn plain_row(label_text: impl Into<SharedString>, desc: Option<SharedString>, control: Option<AnyElement>, t: &Tokens) -> Div {
    row(
        div().flex().flex_col().gap(px(3.)).child(label(label_text, t)).when_some(desc, |this, desc| this.child(description(desc, t))),
        control,
    )
}

/// The 32×18 switch: glides its knob and blends its track with a snappy spring.
pub fn toggle(id: impl Into<ElementId>, on: bool, t: &Tokens, on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    let id: ElementId = id.into();
    let spring_id = SharedString::from(format!("toggle-spring-{id:?}"));
    let track_off = t.border_strong;
    // The vivid blue in both themes, as the light frames draw it.
    let track_on = crate::theme::derive_vivid(t.accent);
    div()
        .id(id)
        .relative()
        .flex_none()
        .w(px(32.))
        .h(px(18.))
        .rounded(px(9.))
        .cursor_pointer()
        // A Tab stop, ringed while the keys are on it; Space flips it.
        .tab_index(0)
        .role(gpui_kit::accesskit::Role::Switch)
        .aria_toggled(if on { gpui_kit::accesskit::Toggled::True } else { gpui_kit::accesskit::Toggled::False })
        .focus_visible({
            let ring = crate::kit::focus_ring(t);
            move |style| style.shadow(ring)
        })
        .on_click(move |_, window, cx| on_toggle(!on, window, cx))
        .child({
            let knob = t.toggle_knob;
            div().absolute().inset_0().rounded(px(9.)).with_spring(
                spring_id,
                SpringAnimation::new(crate::motion::spring_snappy()).to(on),
                move |track, phase| {
                    let p = phase.0.clamp(0., 1.);
                    track
                        .bg(phase.interpolate_clamped(track_off, track_on))
                        .child(div().absolute().top(px(2.)).left(px(2. + 14. * p)).size(px(14.)).rounded_full().bg(knob))
                },
            )
        })
}

/// An outline button ("Change for dove", "Cancel", "Edit .editorconfig").
pub fn outline_button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    t: &Tokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(px(9.))
        .py(px(3.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .text_size(px(12.))
        .line_height(px(15.))
        .text_color(t.text)
        .control(gpui_kit::accesskit::Role::Button, text.clone(), t)
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(text)
}

/// The light filled button ("Allow", "Restart now", "Import").
pub fn primary_button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    t: &Tokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .px(px(10.))
        .py(px(3.))
        .rounded(px(6.))
        .bg(t.text)
        .cursor_pointer()
        .hover(|this| this.opacity(0.9))
        .text_size(px(12.))
        .line_height(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.chrome_bg)
        .control(gpui_kit::accesskit::Role::Button, text.clone(), t)
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(text)
}

/// A blue text link ("Use that", "Reset").
pub fn link(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    size: f32,
    t: &Tokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let text: SharedString = text.into();
    div()
        .id(id)
        .control(gpui_kit::accesskit::Role::Link, text.clone(), t)
        .flex_none()
        .text_size(px(size))
        .line_height(px(15.))
        .text_color(t.blue)
        .cursor_pointer()
        .hover(|this| this.underline())
        .on_click(move |event, window, cx| {
            let _ = event;
            cx.stop_propagation();
            on_click(window, cx)
        })
        .child(text)
}

/// The select's face: the choice's icon, its label and a chevron.
fn select_face(id: SharedString, choice: Option<&Choice>, fallback: &str, open: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id))
        .control(gpui_kit::accesskit::Role::ComboBox, format!("{}: pick another", choice.map_or(fallback, |choice| choice.label)), t)
        .aria_expanded(open)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .pl(px(10.))
        .pr(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(t.surface_subtle)
        .border_1()
        .border_color(if open { t.blue } else { t.border_default })
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .when_some(choice.and_then(|choice| choice.icon), |this, (icon, tone)| {
            this.child(Icon::new(icon).size(px(14.)).text_color(hue(tone, t)))
        })
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(15.))
                .text_color(t.text)
                .child(SharedString::from(choice.map_or(fallback, |choice| choice.label).to_string())),
        )
        .when_some(choice.map(|choice| choice.detail).filter(|detail| !detail.is_empty()), |this, detail| {
            this.child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(detail))
        })
        .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
}

/// What picking a choice does: the value, and whether "Only in <project>"
/// was ticked in its confirm.
pub type OnPick = Rc<dyn Fn(Value, bool, &mut Window, &mut App)>;

/// A dropdown of described choices. `key` names it (unique on the page);
/// `project` is the project's name when the confirm of a risky choice may
/// offer "Only in <project>".
pub fn select(
    key: impl Into<SharedString>,
    choices: &'static [Choice],
    current: &Value,
    project: Option<SharedString>,
    t: &Tokens,
    cx: &App,
    on_pick: OnPick,
) -> AnyElement {
    let key: SharedString = key.into();
    let (open, confirm, only_project) = Popup::get(cx);
    let is_open = open.as_ref() == Some(&key);
    let pending = confirm.filter(|(pending, _)| *pending == key).map(|(_, ix)| ix);
    let chosen = choices.iter().position(|choice| choice.value.matches(current));
    let shown = pending.or(chosen).map(|ix| &choices[ix]);
    let fallback = current.as_str().unwrap_or("").to_string();
    let face_key = key.clone();
    // Named after its setting when it is one ("When Dove opens: Reopen the
    // last projects").
    let setting = key.split('@').next().and_then(|id| crate::settings::registry::find(id.trim_end_matches("-list")));
    let shown_label = shown.map_or(fallback.as_str(), |choice| choice.label).to_string();
    let highlight = is_open.then(|| Popup::highlight(cx)).flatten();
    let click_pick = on_pick.clone();
    let key_down_key = key.clone();
    let has_project = project.is_some();
    // The face keeps the keys while its list is open (as the system's
    // combo boxes do): Enter, Space or Alt+Down open it, the arrows, Home
    // and End move its highlight, Enter or Space picks, Escape or Tab
    // closes; on a risky choice's confirm, Enter confirms and Space ticks
    // "Only in <project>".
    let face = select_face(SharedString::from(format!("select-{key}")), shown, &fallback, is_open || pending.is_some(), t)
        .when_some(setting, |this, setting| this.aria_label(format!("{}: {shown_label}", setting.label)))
        .when(pending.is_some(), |this| this.bg(t.surface_active))
        .on_key_down(move |event, _, cx| {
            let (open, confirm, _) = Popup::get(cx);
            let open = open.as_ref() == Some(&key_down_key);
            let pending = confirm.is_some_and(|(pending, _)| pending == key_down_key);
            let keystroke = &event.keystroke;
            let key = keystroke.key.as_str();
            let alt_only =
                keystroke.modifiers.alt && !keystroke.modifiers.control && !keystroke.modifiers.shift && !keystroke.modifiers.platform;
            match key {
                "down" | "up" if alt_only => {
                    cx.stop_propagation();
                    if open || pending {
                        Popup::close(cx);
                    } else {
                        Popup::open_list(key_down_key.clone(), chosen, cx);
                    }
                }
                "escape" if open || pending => {
                    cx.stop_propagation();
                    Popup::close(cx);
                }
                "tab" if open || pending => Popup::close(cx),
                _ if open && !keystroke.modifiers.modified() => {
                    if let Some(ix) = moved_highlight(key, Popup::highlight(cx), choices.len()) {
                        cx.stop_propagation();
                        Popup::set_highlight(ix, cx);
                    }
                }
                _ => {}
            }
        })
        .on_click(move |event, window, cx| {
            let (open, confirm, only_project) = Popup::get(cx);
            if let ClickEvent::Keyboard(press) = event {
                if let Some((_, ix)) = confirm.filter(|(pending, _)| *pending == face_key) {
                    match press.button {
                        KeyboardButton::Enter => {
                            Popup::close(cx);
                            click_pick(choices[ix].value.value(), only_project, window, cx);
                        }
                        KeyboardButton::Space if has_project => {
                            cx.update_default_global::<Popup, _>(|popup, _| popup.only_project = !popup.only_project);
                            cx.refresh_windows();
                        }
                        KeyboardButton::Space => {}
                    }
                    return;
                }
                if open.as_ref() == Some(&face_key)
                    && let Some(ix) = Popup::highlight(cx)
                {
                    choose(&face_key, choices, ix, chosen, &click_pick, window, cx);
                    return;
                }
            }
            if open.as_ref() == Some(&face_key) {
                Popup::close(cx);
            } else {
                Popup::open_list(face_key.clone(), chosen, cx);
            }
        });
    let list = is_open.then(|| {
        let rows = choices.iter().enumerate().map(|(ix, choice)| {
            let on_pick = on_pick.clone();
            let key = key.clone();
            let picked = Some(ix) == chosen;
            // Not a Tab stop: the face keeps the keys (and focus stays on it
            // when a row is clicked).
            div()
                .id(ix)
                .role(gpui_kit::accesskit::Role::ListBoxOption)
                .aria_label(choice.label)
                .aria_selected(picked)
                .flex()
                .items_start()
                .gap(px(9.))
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded(px(7.))
                .cursor_pointer()
                .when(highlight == Some(ix), |this| this.bg(t.surface_active))
                .on_hover(move |hovered, _, cx| {
                    if *hovered {
                        Popup::set_highlight(ix, cx);
                    }
                })
                .when_some(choice.icon, |this, (icon, tone)| {
                    this.child(div().pt(px(0.5)).child(Icon::new(icon).size(px(15.)).text_color(hue(tone, t))))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(15.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(choice.label),
                        )
                        .when(!choice.description.is_empty(), |this| {
                            this.child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(choice.description))
                        }),
                )
                .when(picked, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(t.blue)))
                .on_click(move |_, window, cx| choose(&key, choices, ix, chosen, &on_pick, window, cx))
                .into_any_element()
        });
        popup_card(t).id("choices").w(px(300.)).p(px(5.)).gap(px(2.)).on_mouse_down_out(|_, _, cx| Popup::close(cx)).children(rows)
    });
    let confirm = pending.and_then(|ix| {
        let ask = choices[ix].confirm?;
        let on_pick = on_pick.clone();
        let value = choices[ix].value.value();
        Some(
            popup_card(t)
                .id("confirm")
                .w(px(320.))
                .px(px(14.))
                .py(px(12.))
                .gap(px(10.))
                .on_mouse_down_out(|_, _, cx| Popup::close(cx))
                .child(div().text_size(px(13.)).line_height(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(ask.title))
                .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(ask.body))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .w_full()
                        .when_some(project.clone(), |this, project| {
                            this.child(
                                div()
                                    .id("only")
                                    .control(gpui_kit::accesskit::Role::CheckBox, format!("Only in {project}"), t)
                                    .aria_toggled(if only_project {
                                        gpui_kit::accesskit::Toggled::True
                                    } else {
                                        gpui_kit::accesskit::Toggled::False
                                    })
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .cursor_pointer()
                                    .on_click(|_, _, cx| {
                                        cx.update_default_global::<Popup, _>(|popup, _| popup.only_project = !popup.only_project);
                                        cx.refresh_windows();
                                    })
                                    .child(checkbox(only_project, t))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .line_height(px(15.))
                                            .text_color(t.text_secondary)
                                            .child(format!("Only in {project}")),
                                    ),
                            )
                        })
                        .child(div().flex_1())
                        .child(outline_button("cancel", "Cancel", t, |_, cx| Popup::close(cx)).px(px(10.)))
                        .child(primary_button("ok", ask.button, t, move |window, cx| {
                            let only = Popup::get(cx).2;
                            Popup::close(cx);
                            on_pick(value.clone(), only, window, cx);
                        })),
                ),
        )
    });
    div()
        .relative()
        .flex_none()
        .child(face)
        .when_some(list.or(confirm), |this, popup| {
            this.child(drop_down(crate::motion::pop_in(SharedString::from(format!("settings-popup-{key}")), popup, -5., cx)))
        })
        .into_any_element()
}

/// Pick row `ix` of a select's open list: a risky choice asks its confirm
/// first; picking the current one just closes the list.
fn choose(
    key: &SharedString,
    choices: &'static [Choice],
    ix: usize,
    chosen: Option<usize>,
    on_pick: &OnPick,
    window: &mut Window,
    cx: &mut App,
) {
    let choice = &choices[ix];
    let picked = Some(ix) == chosen;
    if choice.confirm.is_some() && !picked {
        Popup::set(None, Some((key.clone(), ix)), cx);
    } else {
        Popup::close(cx);
        if !picked {
            on_pick(choice.value.value(), false, window, cx);
        }
    }
}

/// `popup` hanging from the control it opened from: right edges aligned,
/// 5px below it, or 5px above it when it would run off the window's
/// bottom and fits better there (as the kit's menus move to the other side
/// of their row); pushed inside the window when neither fits. A child of
/// the control's `relative` wrapper: it covers the control to find it.
pub fn drop_down(popup: impl IntoElement) -> DropDown {
    DropDown { popup: Some(popup.into_any_element()) }
}

/// See [`drop_down`].
pub struct DropDown {
    popup: Option<AnyElement>,
}

impl IntoElement for DropDown {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for DropDown {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (div().absolute().inset_0().into_any_element().request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        control: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(popup) = self.popup.take() else { return };
        let mut card = anchored()
            .attach(control, Anchor::BottomRight)
            .anchor(Anchor::TopRight)
            .offset(point(px(0.), px(5.)))
            .snap_to_window_with_margin(px(8.))
            .child(popup)
            .into_any_element();
        let viewport = window.viewport_size();
        card.layout_as_root(size(AvailableSpace::Definite(viewport.width), AvailableSpace::Definite(viewport.height)), window, cx);
        window.defer_draw(card, Point::default(), 2, None);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// A small square check box.
pub fn checkbox(checked: bool, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(14.))
        .rounded(px(4.))
        .when(checked, |this| this.bg(t.blue))
        .when(!checked, |this| this.border_1().border_color(t.border_strong))
        .when(checked, |this| this.child(Icon::new(IconName::Check).size(px(11.)).text_color(t.on_accent)))
}

/// The raised card lists and confirms float in.
pub fn popup_card(t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(10.))
        .border_1()
        .border_color(t.border_default)
        .bg(t.raised_bg)
        .shadow(vec![t.drop_shadow(14., 36., 0xb0)])
}

/// A segmented control of `choices` (the design's 7px track, 5px thumbs).
pub fn segmented(key: impl Into<SharedString>, choices: &'static [Choice], current: &Value, t: &Tokens, on_pick: OnPick) -> AnyElement {
    let key: SharedString = key.into();
    div()
        .id(ElementId::Name(format!("seg-{key}").into()))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(7.))
        .bg(t.surface_subtle)
        .children(choices.iter().enumerate().map(|(ix, choice)| {
            let on = choice.value.matches(current);
            let on_pick = on_pick.clone();
            div()
                .id(ix)
                .control(gpui_kit::accesskit::Role::RadioButton, choice.label, t)
                .aria_toggled(gpui_kit::accesskit::Toggled::from(on))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(on, |this| this.bg(t.surface_active))
                .when(!on, |this| this.hover(|this| this.bg(t.surface_hover)))
                .when_some(choice.icon, |this, (icon, tone)| this.child(Icon::new(icon).size(px(13.)).text_color(hue(tone, t))))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .when(on, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!on, |this| this.text_color(t.text_secondary))
                        .child(choice.label),
                )
                .on_click(move |_, window, cx| {
                    if !on {
                        on_pick(choices[ix].value.value(), false, window, cx);
                    }
                })
        }))
        .into_any_element()
}

/// A typed number: the value it is, or why it isn't one.
pub fn parse_number(text: &str, min: f64, max: f64, unit: &str) -> Result<f64, String> {
    let range = || {
        let unit = if unit.is_empty() { String::new() } else { format!(" {unit}") };
        format!("Between {} and {}{unit}.", grouped(min), grouped(max))
    };
    let n: f64 = text.trim().replace(',', "").parse().map_err(|_| range())?;
    if !n.is_finite() || n < min || n > max {
        return Err(range());
    }
    Ok(n)
}

/// A number as JSON: whole numbers as integers.
fn number_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 1e15 { Value::from(n as i64) } else { Value::from(n) }
}

/// A stepper's field, kept between frames under its key.
pub struct StepperField {
    pub input: Entity<InputState>,
    _events: Subscription,
    /// What the field last showed of the stored value, so a change from
    /// elsewhere replaces the text while the field isn't being typed in.
    shown: Option<Value>,
}

/// The field of the stepper `key`, which writes `id` in `scope` when a
/// valid number is entered (Enter, or leaving the field). While typing,
/// the value in use stays: typing 5000 never applies 5, 50 and 500 on the
/// way.
pub fn stepper_field(
    key: impl Into<ElementId>,
    setting: &'static Setting,
    scope: Scope,
    window: &mut Window,
    cx: &mut App,
) -> Entity<StepperField> {
    window.use_keyed_state(key, cx, move |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx));
        let events = cx.subscribe_in(&input, window, move |this: &mut StepperField, input, event: &InputEvent, _, cx| {
            let enter = matches!(event, InputEvent::PressEnter { .. });
            let blur = matches!(event, InputEvent::Blur);
            if enter || blur {
                let Control::Number { min, max, unit, .. } = setting.control else {
                    return;
                };
                if let Ok(n) = parse_number(&input.read(cx).value(), min, max, unit) {
                    let value = number_value(n);
                    if store::shown(setting.id, &scope) != value {
                        store::set(setting.id, &scope, Some(value), cx);
                    }
                }
            }
            if blur {
                // The field shows the value in use again (a refused number
                // goes, a valid one is written as stored: "10,000").
                this.shown = None;
            }
            if enter || blur || matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        StepperField { input, _events: events, shown: None }
    })
}

/// The stepper: − value unit +, its value typed in place. `error` draws it
/// red (the row says why).
pub fn stepper(
    key: SharedString,
    field: &Entity<StepperField>,
    value: &Value,
    setting: &'static Setting,
    scope: Scope,
    window: &mut Window,
    cx: &mut App,
) -> (AnyElement, Option<String>) {
    let t = tokens(cx);
    let Control::Number { min, max, step, unit } = setting.control else {
        return (div().into_any_element(), None);
    };
    let current = value.as_f64().unwrap_or(min);
    let input = field.read(cx).input.clone();
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    if !focused && field.read(cx).shown.as_ref() != Some(value) {
        // "10,000": typed numbers may have the commas too.
        let text = value.as_f64().map_or_else(|| setting.describe(value).trim_end_matches(unit).trim().to_string(), grouped);
        input.update(cx, |input, cx| input.set_value(text, window, cx));
        field.update(cx, |field, _| field.shown = Some(value.clone()));
    }
    let typed = input.read(cx).value().to_string();
    let error = focused
        .then(|| parse_number(&typed, min, max, unit).err())
        .flatten()
        .map(|range| format!("{range} Still using {}.", setting.describe(value)));
    let bad = error.is_some();
    let bump = |delta: f64| {
        let scope = scope.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let next = (current + delta).clamp(min, max);
            if next != current {
                store::set(setting.id, &scope, Some(number_value(next)), cx);
            }
        }
    };
    // Room for every digit and the caret after them (a narrower field
    // scrolls the first digit away), and no more: the frame's cell hugs them.
    let width = typed.chars().map(|c| if c.is_ascii_digit() { 8. } else { 4.5 }).sum::<f32>().max(16.) + 8.;
    let element = div()
        .id(ElementId::Name(format!("stepper-{key}").into()))
        .flex()
        .flex_none()
        .items_center()
        .h(px(28.))
        .rounded(px(6.))
        .bg(t.surface_subtle)
        .when(bad, |this| this.border(px(1.5)).border_color(t.red))
        .when(!bad, |this| this.border_1().border_color(t.border_default))
        .child(
            div()
                .id("minus")
                .control(gpui_kit::accesskit::Role::Button, "Less", &t)
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .on_click(bump(-step))
                .child(Icon::new(IconName::Minus).size(px(16.)).text_color(t.text_secondary)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .h(px(26.))
                .px(px(8.))
                .border_l_1()
                .border_r_1()
                .border_color(t.border_subtle)
                .child(
                    div()
                        .w(px(width))
                        .text_color(if bad { t.red } else { t.text })
                        .child(Input::new(&input).appearance(false).px_0().py_0().text_size(px(12.5))),
                )
                .when(!unit.is_empty(), |this| {
                    this.child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(unit))
                }),
        )
        .child(
            div()
                .id("plus")
                .control(gpui_kit::accesskit::Role::Button, "More", &t)
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .on_click(bump(step))
                .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text_secondary)),
        )
        .into_any_element();
    (element, error)
}

/// What a chips list's change does with the new list.
pub type OnChips = Rc<dyn Fn(Vec<String>, &mut Window, &mut App)>;

/// A chips list's Add field, kept between frames under its key, with the
/// list and handler of the latest frame (the field outlives the frame it
/// was made in).
pub struct ChipsField {
    pub input: Entity<InputState>,
    pub adding: bool,
    items: Vec<String>,
    on_change: OnChips,
    _events: Subscription,
}

/// Chips: each string with ×, and Add (a field while typing; Enter adds,
/// Esc or leaving it cancels). `on_change` gets the new list.
pub fn chips(
    key: impl Into<SharedString>,
    items: &[String],
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut App,
    on_change: OnChips,
) -> AnyElement {
    let key: SharedString = key.into();
    let t = tokens(cx);
    let list: Vec<String> = items.to_vec();
    let field = {
        let on_change = on_change.clone();
        window.use_keyed_state(ElementId::Name(format!("chips-{key}").into()), cx, move |window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let events = cx.subscribe_in(&input, window, move |this: &mut ChipsField, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let text = input.read(cx).value().trim().to_string();
                    this.adding = false;
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    if !text.is_empty() && !this.items.contains(&text) {
                        let mut next = this.items.clone();
                        next.push(text);
                        (this.on_change.clone())(next, window, cx);
                    }
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.adding = false;
                    cx.notify();
                }
                _ => {}
            });
            ChipsField { input, adding: false, items: Vec::new(), on_change, _events: events }
        })
    };
    field.update(cx, |field, _| {
        field.items = list.clone();
        field.on_change = on_change.clone();
    });
    let adding = field.read(cx).adding;
    let input = field.read(cx).input.clone();
    let chip_rows = list.iter().enumerate().map(|(ix, item)| {
        let on_change = on_change.clone();
        let list = list.clone();
        div()
            .id(ix)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .pl(px(8.))
            .pr(px(6.))
            .py(px(2.))
            .rounded(px(5.))
            .bg(t.surface_active)
            .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).line_height(px(15.)).text_color(t.text).child(item.clone()))
            .child(
                div()
                    .id("remove")
                    .control(gpui_kit::accesskit::Role::Button, format!("Remove {item}"), &t)
                    .cursor_pointer()
                    .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted))
                    .on_click(move |_, window, cx| {
                        let mut next = list.clone();
                        next.remove(ix);
                        on_change(next, window, cx);
                    }),
            )
            .into_any_element()
    });
    let add = if adding {
        div()
            .w(px(140.))
            .px(px(6.))
            .py(px(2.))
            .rounded(px(5.))
            .border_1()
            .border_color(t.blue)
            .font_family(t.mono_font.clone())
            .child(Input::new(&input).appearance(false).px_0().py_0().text_size(px(11.5)))
            .into_any_element()
    } else {
        let field = field.clone();
        div()
            .id("add")
            .control(gpui_kit::accesskit::Role::Button, "Add", &t)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .pl(px(6.))
            .pr(px(8.))
            .py(px(2.))
            .rounded(px(5.))
            .border_1()
            .border_color(t.border_strong)
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text_secondary))
            .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_secondary).child("Add"))
            .on_click(move |_, window, cx| {
                field.update(cx, |field, cx| {
                    field.adding = true;
                    field.input.update(cx, |input, cx| input.focus(window, cx));
                    cx.notify();
                });
            })
            .into_any_element()
    };
    div()
        .id(ElementId::Name(format!("chips-{key}").into()))
        .flex()
        .flex_wrap()
        .justify_end()
        .items_center()
        .gap(px(6.))
        .max_w(px(300.))
        .min_w_0()
        // Add follows the chips, wrapping with them, at the right.
        .children(chip_rows)
        .child(add)
        .into_any_element()
}

/// A text field that saves on Enter and when left.
pub struct TextField {
    pub input: Entity<InputState>,
    shown: Option<Value>,
    _events: Subscription,
}

/// The text control of `setting` in `scope`.
pub fn text_field(key: impl Into<ElementId>, row: &RowCx, placeholder: &'static str, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let setting = row.setting;
    let scope = row.scope.clone();
    let field = window.use_keyed_state(key, cx, move |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let events = cx.subscribe_in(&input, window, move |this: &mut TextField, input, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let text = input.read(cx).value().to_string();
                let value = Value::from(text);
                if store::shown(setting.id, &scope) != value {
                    this.shown = Some(value.clone());
                    store::set(setting.id, &scope, Some(value), cx);
                }
            }
        });
        TextField { input, shown: None, _events: events }
    });
    let input = field.read(cx).input.clone();
    if !input.read(cx).focus_handle(cx).is_focused(window) && field.read(cx).shown.as_ref() != Some(&row.value) {
        let text = row.value.as_str().unwrap_or_default().to_string();
        input.update(cx, |input, cx| input.set_value(text, window, cx));
        let value = row.value.clone();
        field.update(cx, |field, _| field.shown = Some(value));
    }
    div()
        .flex_none()
        .w(px(220.))
        .max_w_full()
        .h(px(26.))
        .flex()
        .items_center()
        .px(px(8.))
        .rounded(px(6.))
        .bg(t.surface_subtle)
        .border_1()
        .border_color(t.border_default)
        .child(Input::new(&input).appearance(false).px_0().py_0().text_size(px(12.5)))
        .into_any_element()
}

/// The project's name (its folder's), for "dove only".
pub fn project_name(root: &std::path::Path) -> SharedString {
    root.file_name().map_or_else(|| root.to_string_lossy().to_string(), |name| name.to_string_lossy().to_string()).into()
}

/// The control of `row`'s setting in its scope, and why a typed value was
/// refused (a stepper's).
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
                    toggle(ElementId::Name(format!("toggle-{key}").into()), on, &t, move |on, _, cx| {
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
            (Some(select(key, choices, &row.value, project, &t, cx, pick)), None)
        }
        Control::Segmented(choices) => (Some(segmented(key, choices, &row.value, &t, pick)), None),
        Control::Number { .. } => {
            let field = stepper_field(ElementId::Name(format!("stepper-field-{key}").into()), setting, row.scope.clone(), window, cx);
            let (element, error) = stepper(key, &field, &row.value, setting, row.scope.clone(), window, cx);
            (Some(element), error)
        }
        Control::Chips { add } => {
            // Mutate only the scope's own (non-overlaid) list so read-only CLI
            // `--config` overlays never leak onto disk when editing chips.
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
            (Some(chips(key, &items, add, window, cx, on_change)), None)
        }
        Control::Text { placeholder } => {
            (Some(text_field(ElementId::Name(format!("text-{key}").into()), row, placeholder, window, cx)), None)
        }
        Control::Custom(render) => (Some(render(row, window, cx)), None),
        Control::Block(_) | Control::Header(_) | Control::Note(_) | Control::NoteWith(_) => (None, None),
    }
}

/// The hover card of Reset: what it does and the value it goes back to.
fn reset_tooltip(back_to: String, window: &mut Window, cx: &mut App) -> AnyView {
    Tooltip::element(move |_, cx| {
        let t = tokens(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .child(div().text_size(px(12.)).text_color(t.text).child("Back to the default"))
            .child(div().text_size(px(11.)).text_color(t.text_muted).child(back_to.clone()))
    })
    .build(window, cx)
}

/// A muted line under a section's card.
pub fn note(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().px(px(4.)).text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(text.into())
}

/// One registry setting as the standard row: the label line (changed dot,
/// label, the project's marker, Reset on hover), the description (or the
/// project's "Everywhere else: … Use that", or why a typed value was
/// refused) and the control. In a project's scope a setting the project
/// doesn't set shows dimmed with "Change for <project>"; a block draws
/// itself.
pub fn setting_row(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    match row.setting.control {
        // A header found by the search: as a row of the results card.
        Control::Header(render) if row.in_search => {
            return div().w_full().px(px(ROW_PAD_X)).py(px(ROW_PAD_Y)).child(render(row, window, cx)).into_any_element();
        }
        Control::Block(render) | Control::Header(render) => return render(row, window, cx),
        Control::Note(text) => return note(text, &tokens(cx)).into_any_element(),
        Control::NoteWith(text) => {
            return text(cx).map_or_else(|| div().into_any_element(), |text| note(text, &tokens(cx)).into_any_element());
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
    // In every project's scope, the shown project's own value.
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
        link(ElementId::Name(format!("reset-{}", setting.id).into()), "Reset", 11.5, &t, move |_, cx| {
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
        .gap(px(6.))
        .when(row.changed, |this| this.child(changed_dot(&t)))
        .when_some(setting.icon, |this, icon| this.child(Icon::new(icon).size(px(13.)).text_color(t.text_secondary)))
        .child(label(setting.label, &t))
        .children(provenance_badge)
        .children(marker)
        .children(reset);
    // A value that doesn't fit: the red line goes under the description.
    let error_line = error.map(|error| {
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.red).child(error))
            .into_any_element()
    });
    let under: Option<AnyElement> = if waiting {
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(Icon::new(IconName::Check).size(px(13.)).text_color(t.green))
                .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.green).child("Saved"))
                .into_any_element(),
        )
    } else if let (Scope::Project(_), true) = (&row.scope, row.changed) {
        let everywhere = store::value(setting.id, None);
        let scope = row.scope.clone();
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .text_color(t.text_muted)
                        .child(format!("Everywhere else: {}", setting.describe(&everywhere))),
                )
                .child(link(ElementId::Name(format!("use-that-{}", setting.id).into()), "Use that", 12., &t, move |_, cx| {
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
        (!text.is_empty()).then(|| description(text, &t).truncate().into_any_element())
    } else {
        (!setting.description.is_empty()).then(|| description(setting.description, &t).into_any_element())
    };
    let below = setting.below.and_then(|below| below(row, cx));
    row_shell(div().child(label_line).children(under).children(below).children(error_line), control)
        .id(ElementId::Name(group.clone()))
        .group(group)
        .into_any_element()
}

/// A row's frame around its text column and control.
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
        div().opacity(0.5).child(label(setting.label, &t)).child(description(text, &t)),
        setting.project.then(|| {
            // The button keeps its own hover: the dimming is on a wrapper.
            div()
                .id(ElementId::Name(format!("change-for-wrap-{}", setting.id).into()))
                .opacity(0.5)
                .hover(|this| this.opacity(1.))
                .child(outline_button(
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

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn list_keys_stop_at_the_ends() {
        assert_eq!(moved_highlight("down", Some(0), 3), Some(1));
        assert_eq!(moved_highlight("down", Some(2), 3), Some(2));
        assert_eq!(moved_highlight("up", Some(0), 3), Some(0));
        assert_eq!(moved_highlight("down", None, 3), Some(0));
        assert_eq!(moved_highlight("up", None, 3), Some(2));
        assert_eq!(moved_highlight("end", Some(0), 3), Some(2));
        assert_eq!(moved_highlight("home", Some(2), 3), Some(0));
        assert_eq!(moved_highlight("a", Some(1), 3), None);
        assert_eq!(moved_highlight("down", None, 0), None);
    }

    #[test]
    fn a_number_out_of_range_says_the_range() {
        assert_eq!(parse_number("300", 0., 2000., "ms"), Ok(300.));
        assert_eq!(parse_number("1,500", 0., 2000., "ms"), Ok(1500.));
        assert_eq!(parse_number("5000", 0., 2000., "ms"), Err("Between 0 and 2,000 ms.".to_string()));
        assert_eq!(parse_number("abc", 1., 16., ""), Err("Between 1 and 16.".to_string()));
        assert!(parse_number("NaN", 0., 1., "").is_err());
    }

    #[test]
    fn thousands_are_grouped() {
        assert_eq!(grouped(2000.), "2,000");
        assert_eq!(grouped(1234567.), "1,234,567");
        assert_eq!(grouped(150.), "150");
        assert_eq!(grouped(0.5), "0.5");
    }
}
