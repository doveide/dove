//! Dropdown select control ([`Select`], [`select`]), anchored [`DropDown`]
//! overlay, and shared [`Popup`] global state.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::{
    kit::{Btn, Color, Control as _, DynamicSpacing, RadiusScale, TextScale, checkbox, popup_card},
    settings::registry::{Choice, Hue},
    theme::{Tokens, tokens},
};

/// The one list or confirm open on a page (at most one at a time).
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

    pub(crate) fn open_key(cx: &App) -> Option<SharedString> {
        cx.try_global::<Popup>().and_then(|popup| popup.open.clone())
    }

    fn get(cx: &App) -> (Option<SharedString>, Option<(SharedString, usize)>, bool) {
        cx.try_global::<Popup>().map(|popup| (popup.open.clone(), popup.confirm.clone(), popup.only_project)).unwrap_or_default()
    }

    pub(crate) fn highlight(cx: &App) -> Option<usize> {
        cx.try_global::<Popup>().and_then(|popup| popup.highlight)
    }

    fn set(open: Option<SharedString>, confirm: Option<(SharedString, usize)>, cx: &mut App) {
        cx.set_global(Popup { open, highlight: None, confirm, only_project: false });
        cx.refresh_windows();
    }

    /// Open `key`'s list with row `highlight` under the keys.
    pub(crate) fn open_list(key: SharedString, highlight: Option<usize>, cx: &mut App) {
        cx.set_global(Popup { open: Some(key), highlight, confirm: None, only_project: false });
        cx.refresh_windows();
    }

    pub(crate) fn set_highlight(highlight: usize, cx: &mut App) {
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

/// Resolve a settings choice's [`Hue`] through semantic [`Color`].
pub fn choice_hue(hue: Hue, t: &Tokens) -> Hsla {
    match hue {
        Hue::Green => Color::Green.resolve(t),
        Hue::Yellow => Color::Yellow.resolve(t),
        Hue::Red => Color::Red.resolve(t),
    }
}

/// An option for a standalone [`Select`] dropdown.
#[derive(Clone, Debug)]
pub struct SelectOption {
    pub label: SharedString,
    pub detail: Option<SharedString>,
    pub description: Option<SharedString>,
    pub icon: Option<(IconName, Color)>,
}

impl SelectOption {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self { label: label.into(), detail: None, description: None, icon: None }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn description(mut self, desc: impl Into<SharedString>) -> Self {
        self.description = Some(desc.into());
        self
    }

    pub fn icon(mut self, icon: IconName, color: Color) -> Self {
        self.icon = Some((icon, color));
        self
    }
}

type IndexHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Standalone dropdown select backed by the shared [`Popup`] global.
#[derive(IntoElement)]
pub struct Select {
    key: SharedString,
    options: Vec<SelectOption>,
    selected: usize,
    placeholder: SharedString,
    on_select: Option<IndexHandler>,
}

impl Select {
    pub fn new(key: impl Into<SharedString>, options: Vec<SelectOption>) -> Self {
        Self { key: key.into(), options, selected: 0, placeholder: "Select…".into(), on_select: None }
    }

    pub fn selected(mut self, index: usize) -> Self {
        self.selected = index;
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Select {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let (open, _, _) = Popup::get(cx);
        let is_open = open.as_ref() == Some(&self.key);
        let highlight = is_open.then(|| Popup::highlight(cx)).flatten();
        let current = self.options.get(self.selected);
        let shown_label = current.map_or(self.placeholder.clone(), |opt| opt.label.clone());
        let len = self.options.len();
        let selected = self.selected;

        let face_key = self.key.clone();
        let key_down_key = self.key.clone();
        let click_select = self.on_select.clone();
        let face = div()
            .id(ElementId::Name(format!("select-{}", self.key).into()))
            .control(accesskit::Role::ComboBox, format!("{shown_label}: pick another"), &t)
            .aria_expanded(is_open)
            .flex()
            .flex_none()
            .items_center()
            .gap(DynamicSpacing::Base06.of(&t))
            .pl(DynamicSpacing::Base08.of(&t))
            .pr(DynamicSpacing::Base06.of(&t))
            .py(DynamicSpacing::Base04.of(&t))
            .rounded(RadiusScale::Md.of(&t))
            .bg(Color::Subtle.resolve(&t))
            .border_1()
            .border_color(if is_open { Color::Accent.resolve(&t) } else { Color::BorderDefault.resolve(&t) })
            .cursor_pointer()
            .hover(|this| this.bg(Color::Hover.resolve(&t)))
            .when_some(current.and_then(|opt| opt.icon), |this, (icon, color)| {
                this.child(Icon::new(icon).size(px(14.)).text_color(color.resolve(&t)))
            })
            .child(
                div()
                    .text_size(TextScale::Base.of(&t))
                    .line_height(TextScale::Sm.line_height(t.density))
                    .text_color(Color::Default.resolve(&t))
                    .child(shown_label),
            )
            .when_some(current.and_then(|opt| opt.detail.clone()), |this, detail| {
                this.child(
                    div()
                        .text_size(TextScale::Sm.of(&t))
                        .line_height(TextScale::Sm.line_height(t.density))
                        .text_color(Color::Muted.resolve(&t))
                        .child(detail),
                )
            })
            .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(Color::Muted.resolve(&t)))
            .on_key_down(move |event, _, cx| {
                let (open, _, _) = Popup::get(cx);
                let open = open.as_ref() == Some(&key_down_key);
                let key = event.keystroke.key.as_str();
                match key {
                    "escape" if open => {
                        cx.stop_propagation();
                        Popup::close(cx);
                    }
                    "tab" if open => Popup::close(cx),
                    _ if open && !event.keystroke.modifiers.modified() => {
                        if let Some(ix) = moved_highlight(key, Popup::highlight(cx), len) {
                            cx.stop_propagation();
                            Popup::set_highlight(ix, cx);
                        }
                    }
                    _ => {}
                }
            })
            .on_click(move |event, window, cx| {
                let (open, _, _) = Popup::get(cx);
                if matches!(event, ClickEvent::Keyboard(_))
                    && open.as_ref() == Some(&face_key)
                    && let Some(ix) = Popup::highlight(cx)
                {
                    Popup::close(cx);
                    if let Some(handler) = &click_select {
                        handler(ix, window, cx);
                    }
                    return;
                }
                if open.as_ref() == Some(&face_key) {
                    Popup::close(cx);
                } else {
                    Popup::open_list(face_key.clone(), Some(selected), cx);
                }
            });

        let list = is_open.then(|| {
            let rows = self.options.into_iter().enumerate().map(|(ix, opt)| {
                let on_select = self.on_select.clone();
                let picked = ix == selected;
                div()
                    .id(ix)
                    .role(accesskit::Role::ListBoxOption)
                    .aria_label(opt.label.clone())
                    .aria_selected(picked)
                    .flex()
                    .items_start()
                    .gap(DynamicSpacing::Base08.of(&t))
                    .w_full()
                    .px(DynamicSpacing::Base08.of(&t))
                    .py(DynamicSpacing::Base06.of(&t))
                    .rounded(RadiusScale::Md.of(&t))
                    .cursor_pointer()
                    .when(highlight == Some(ix), |this| this.bg(Color::Active.resolve(&t)))
                    .on_hover(move |hovered, _, cx| {
                        if *hovered {
                            Popup::set_highlight(ix, cx);
                        }
                    })
                    .when_some(opt.icon, |this, (icon, color)| {
                        this.child(div().pt(px(0.5)).child(Icon::new(icon).size(px(15.)).text_color(color.resolve(&t))))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(DynamicSpacing::Base02.of(&t))
                            .child(
                                div()
                                    .text_size(TextScale::Base.of(&t))
                                    .line_height(TextScale::Sm.line_height(t.density))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Color::Default.resolve(&t))
                                    .child(opt.label),
                            )
                            .when_some(opt.description, |this, desc| {
                                this.child(
                                    div()
                                        .text_size(TextScale::Sm.of(&t))
                                        .line_height(TextScale::Sm.line_height(t.density))
                                        .text_color(Color::Muted.resolve(&t))
                                        .child(desc),
                                )
                            }),
                    )
                    .when(picked, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(Color::Accent.resolve(&t))))
                    .on_click(move |_, window, cx| {
                        Popup::close(cx);
                        if let Some(handler) = &on_select {
                            handler(ix, window, cx);
                        }
                    })
                    .into_any_element()
            });
            popup_card(&t)
                .id("select-choices")
                .w(px(260.))
                .p(DynamicSpacing::Base04.of(&t))
                .gap(DynamicSpacing::Base02.of(&t))
                .on_mouse_down_out(|_, _, cx| Popup::close(cx))
                .children(rows)
        });

        let key = self.key;
        div().relative().flex_none().child(face).when_some(list, |this, popup| {
            this.child(drop_down(crate::motion::pop_in(SharedString::from(format!("kit-select-{key}")), popup, -5., cx)))
        })
    }
}

/// The select's face: the choice's icon, its label and a chevron.
fn select_face(id: SharedString, choice: Option<&Choice>, fallback: &str, open: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id))
        .control(accesskit::Role::ComboBox, format!("{}: pick another", choice.map_or(fallback, |choice| choice.label)), t)
        .aria_expanded(open)
        .flex()
        .flex_none()
        .items_center()
        .gap(DynamicSpacing::Base06.of(t))
        .pl(px(10.))
        .pr(px(8.))
        .py(px(4.))
        .rounded(RadiusScale::Md.of(t))
        .bg(Color::Subtle.resolve(t))
        .border_1()
        .border_color(if open { Color::Info.resolve(t) } else { Color::BorderDefault.resolve(t) })
        .cursor_pointer()
        .hover(|this| this.bg(Color::Hover.resolve(t)))
        .when_some(choice.and_then(|choice| choice.icon), |this, (icon, tone)| {
            this.child(Icon::new(icon).size(px(14.)).text_color(choice_hue(tone, t)))
        })
        .child(
            div()
                .text_size(TextScale::Base.of(t))
                .line_height(px(15.))
                .text_color(Color::Default.resolve(t))
                .child(SharedString::from(choice.map_or(fallback, |choice| choice.label).to_string())),
        )
        .when_some(choice.map(|choice| choice.detail).filter(|detail| !detail.is_empty()), |this, detail| {
            this.child(div().text_size(TextScale::Sm.of(t)).line_height(px(14.)).text_color(Color::Muted.resolve(t)).child(detail))
        })
        .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(Color::Muted.resolve(t)))
}

/// What picking a choice does: the value, and whether "Only in <project>"
/// was ticked in its confirm.
pub type OnPick = Rc<dyn Fn(Value, bool, &mut Window, &mut App)>;

/// A dropdown of described registry [`Choice`] items. `key` names it (unique on
/// the page); `project` is the project's name when the confirm of a risky
/// choice may offer "Only in <project>".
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
    let setting = key.split('@').next().and_then(|id| crate::settings::registry::find(id.trim_end_matches("-list")));
    let shown_label = shown.map_or(fallback.as_str(), |choice| choice.label).to_string();
    let highlight = is_open.then(|| Popup::highlight(cx)).flatten();
    let click_pick = on_pick.clone();
    let key_down_key = key.clone();
    let has_project = project.is_some();

    let face = select_face(SharedString::from(format!("select-{key}")), shown, &fallback, is_open || pending.is_some(), t)
        .when_some(setting, |this, setting| this.aria_label(format!("{}: {shown_label}", setting.label)))
        .when(pending.is_some(), |this| this.bg(Color::Active.resolve(t)))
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
            div()
                .id(ix)
                .role(accesskit::Role::ListBoxOption)
                .aria_label(choice.label)
                .aria_selected(picked)
                .flex()
                .items_start()
                .gap(px(9.))
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded(RadiusScale::Md.of(t))
                .cursor_pointer()
                .when(highlight == Some(ix), |this| this.bg(Color::Active.resolve(t)))
                .on_hover(move |hovered, _, cx| {
                    if *hovered {
                        Popup::set_highlight(ix, cx);
                    }
                })
                .when_some(choice.icon, |this, (icon, tone)| {
                    this.child(div().pt(px(0.5)).child(Icon::new(icon).size(px(15.)).text_color(choice_hue(tone, t))))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(DynamicSpacing::Base02.of(t))
                        .child(
                            div()
                                .text_size(TextScale::Base.of(t))
                                .line_height(px(15.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Color::Default.resolve(t))
                                .child(choice.label),
                        )
                        .when(!choice.description.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_size(TextScale::Sm.of(t))
                                    .line_height(px(16.))
                                    .text_color(Color::Muted.resolve(t))
                                    .child(choice.description),
                            )
                        }),
                )
                .when(picked, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(Color::Info.resolve(t))))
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
                .child(
                    div()
                        .text_size(TextScale::Md.of(t))
                        .line_height(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Color::Default.resolve(t))
                        .child(ask.title),
                )
                .child(div().text_size(TextScale::Base.of(t)).line_height(px(18.)).text_color(Color::Secondary.resolve(t)).child(ask.body))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(DynamicSpacing::Base06.of(t))
                        .w_full()
                        .when_some(project.clone(), |this, project| {
                            this.child(
                                div()
                                    .id("only")
                                    .control(accesskit::Role::CheckBox, format!("Only in {project}"), t)
                                    .aria_toggled(if only_project { accesskit::Toggled::True } else { accesskit::Toggled::False })
                                    .flex()
                                    .items_center()
                                    .gap(DynamicSpacing::Base06.of(t))
                                    .cursor_pointer()
                                    .on_click(|_, _, cx| {
                                        cx.update_default_global::<Popup, _>(|popup, _| popup.only_project = !popup.only_project);
                                        cx.refresh_windows();
                                    })
                                    .child(checkbox(only_project, t))
                                    .child(
                                        div()
                                            .text_size(TextScale::Base.of(t))
                                            .line_height(px(15.))
                                            .text_color(Color::Secondary.resolve(t))
                                            .child(format!("Only in {project}")),
                                    ),
                            )
                        })
                        .child(div().flex_1())
                        .child(Btn::new("cancel", "Cancel").outline().on_click(|_, _, cx| Popup::close(cx)))
                        .child(Btn::new("ok", ask.button).primary().on_click(move |_, window, cx| {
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
/// 5px below it, or pushed inside the window when it would clip. A child of
/// the control's `relative` wrapper.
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

#[cfg(test)]
mod tests {
    use super::*;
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
}
