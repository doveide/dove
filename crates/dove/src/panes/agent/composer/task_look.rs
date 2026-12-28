//! The agents panel's chat box, as "Dove IDE · Code view" draws it (layer
//! `Agents panel › composer`): a raised card with, top to bottom, the reply
//! a message answers ("Replying to “I split it…”", 15832 row 3), the
//! context chips ("gutter.rs 46–48", "+ Context") with the context ring and
//! its percentage at the right, the prompt, and the bar: Ask / Always
//! allow, the model ("Opus 5.5"), the mic and send. While the task works
//! Stop shows (beside send once something is typed), and Esc asks to stop it,
//! draft or not (with what Ask / Always allow do
//! showing, Esc only closes that). Hovering Ask / Always allow shows what each does
//! (33355 "Hover Ask / Always allow").

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::Textarea,
    kbd::Kbd,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Chip, ChipSource, Composer, ComposerEvent, TaskLook, attach,
    keys::{KeyState, TaskEscape, task_buttons, task_escape},
};
use crate::{
    kit::{Control as _, ring},
    panes::explorer::DraggedEntries,
    tasks::Permission,
    theme::{Tokens, with_alpha},
};

impl Composer {
    pub(super) fn render_task(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let look = self.task.clone().unwrap_or_default();
        let reply = look.reply.as_ref().map(|(preview, _)| self.render_reply(preview.clone(), t, cx));
        let context = self.render_context_row(&look, t, cx);
        let prompt = match () {
            #[cfg(feature = "voice")]
            () if self.is_dictating() => self.render_dictated(t, cx),
            // The editor's own 4px inset lines the text up with the card's padding.
            () => div().mx(px(-4.)).child(Textarea::new(&self.input).appearance(false).xsmall().text_size(px(13.))).into_any_element(),
        };
        let bar = self.render_task_bar(&look, t, window, cx);
        let tip = (self.permission_tip[0] || self.permission_tip[1]).then(|| render_permission_tip(look.external_cli, t, cx));
        let btw_hint = self.btw_active.then(|| {
            let note =
                if self.busy { "Forking side thread · main task keeps running" } else { "Forking side thread · keeps this chat clean" };
            h_flex().id("task-composer-btw-hint").mb(px(6.)).w_full().min_w_0().child(
                h_flex()
                    .id("task-composer-btw-hint-pill")
                    .min_w_0()
                    .max_w_full()
                    .gap(px(6.))
                    .py(px(3.))
                    .px(px(9.))
                    .rounded(px(20.))
                    .bg(with_alpha(t.purple, 0x24))
                    .border_1()
                    .border_color(with_alpha(t.purple, 0x66))
                    .items_center()
                    .managed_tooltip(move |window, cx| Tooltip::new(note).build(window, cx))
                    .child(div().flex_none().size(px(6.)).rounded(px(3.)).bg(t.purple))
                    .child(div().min_w_0().truncate().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.purple).child(note)),
            )
        });
        let border = if self.btw_active { with_alpha(t.purple, 0x66) } else { t.border_default };
        let (drop_border, drop_tint) = (t.blue, with_alpha(t.blue, 0x14));
        // Standalone hosts (Agents board's new-task dock) let the card handle
        // drops itself; panel hosts (TaskView, AgentsPanel) disable this and
        // show one panel-wide "Drop to attach" target instead.
        let card = v_flex()
            .id("task-composer")
            .w_full()
            .gap(px(8.))
            .pt(px(9.))
            .pr(px(10.))
            .pb(px(8.))
            .pl(px(10.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(border)
            .when(self.own_drop_target, |card| {
                card.drag_over::<ExternalPaths>(move |style, paths, _, _| {
                    if attach::has_attachable_file(paths.paths()) { style.border_color(drop_border).bg(drop_tint) } else { style }
                })
                .drag_over::<DraggedEntries>(move |style, drag, _, _| {
                    if attach::has_attachable_file(drag.paths()) { style.border_color(drop_border).bg(drop_tint) } else { style }
                })
                .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                    this.attach_paths(paths.paths().to_vec(), window, cx);
                }))
                .on_drop(cx.listener(|this, drag: &DraggedEntries, window, cx| {
                    drag.clear_tree(cx);
                    this.attach_paths(drag.paths().to_vec(), window, cx);
                }))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if !this.is_dictating() {
                        this.input.focus_handle(cx).focus(window, cx);
                        // Else the chat around it, which tracks focus, takes
                        // it back as the press bubbles up.
                        window.prevent_default();
                    }
                }),
            )
            .children(reply)
            .child(context)
            .child(prompt)
            .child(bar);
        v_flex().relative().w_full().children(btw_hint).child(card).children(tip).into_any_element()
    }

    /// "▍↩ Replying to “I split it into 4 steps and…”  ×".
    fn render_reply(&self, preview: SharedString, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let hover = t.text;
        h_flex()
            .w_full()
            .gap(px(7.))
            .py(px(5.))
            .px(px(8.))
            .rounded(px(7.))
            .bg(t.surface_subtle)
            .child(div().flex_none().w(px(2.)).h(px(16.)).rounded(px(1.)).bg(t.text_muted))
            .child(Icon::new(IconName::Reply).size(px(13.)).text_color(t.text_muted))
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child("Replying to"))
            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text).child(SharedString::from(format!("“{preview}”"))))
            .child(div().flex_1())
            .child(
                div()
                    .id("task-composer-reply-close")
                    .control(gpui_kit::accesskit::Role::Button, "Don't reply to it", t)
                    .flex_none()
                    .cursor_pointer()
                    .text_color(t.text_muted)
                    .hover(move |this| this.text_color(hover))
                    .child(Icon::new(IconName::X).size(px(16.)))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.set_reply(None, window, cx);
                    })),
            )
            .into_any_element()
    }

    /// The chips, "+ Context", optional `/btw` Promote action, and the context ring.
    fn render_context_row(&self, look: &TaskLook, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let chips: Vec<AnyElement> = self.chips.iter().enumerate().map(|(ix, chip)| task_chip(ix, chip, t, cx)).collect();
        let add_bounds = self.add_bounds.clone();
        let hover = t.surface_hover;
        let add = h_flex()
            .id("task-composer-add")
            .control(gpui_kit::accesskit::Role::Button, "Add context", t)
            .relative()
            .flex_none()
            .gap(px(4.))
            .py(px(2.))
            .pr(px(7.))
            .pl(px(5.))
            .rounded(px(5.))
            .border_1()
            .border_color(t.border_default)
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text_muted))
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Context"))
            .child(canvas(move |bounds, _, _| add_bounds.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                cx.emit(ComposerEvent::AddContext);
            }));
        let compacting_pill = self.compacting.is_some().then(|| {
            h_flex()
                .id("task-composer-compacting")
                .flex_none()
                .gap(px(4.))
                .py(px(2.))
                .px(px(6.))
                .rounded(px(5.))
                .bg(with_alpha(t.purple, 0x1a))
                .items_center()
                .child(Icon::new(IconName::Minimize2).size(px(12.)).text_color(t.purple))
                .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.purple).child("Compacting…"))
        });
        let ring = self.context.map(|context| {
            let used = context.used.clamp(0., 1.);
            let full = used >= crate::ai::context_warning();
            let (ring_color, text_color) = if full { (t.yellow, t.yellow) } else { (t.text, t.text_muted) };
            let ring_bounds = self.ring_bounds.clone();
            h_flex()
                .id("task-composer-ring")
                .control(gpui_kit::accesskit::Role::Button, format!("Context: {}% used", (used * 100.).round() as u32), t)
                .relative()
                .flex_none()
                .gap(px(5.))
                .when(full, |this| this.py(px(2.)).pl(px(5.)).pr(px(6.)).rounded(px(6.)).bg(t.surface_active))
                .cursor_pointer()
                .child(ring(16., 2., used, ring_color, t))
                .child(
                    div()
                        .text_size(px(11.5))
                        .when(full, |this| this.font_weight(FontWeight::MEDIUM))
                        .text_color(text_color)
                        .child(SharedString::from(format!("{}%", (used * 100.).round() as u32))),
                )
                .child(canvas(move |bounds, _, _| ring_bounds.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .managed_tooltip(|window, cx| Tooltip::new("What fills the context").build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ComposerEvent::ContextDetails);
                }))
        });
        let promote = look.side_thread.then(|| {
            let hover = t.text;
            let hover_bg = t.surface_subtle;
            div()
                .id("task-composer-promote")
                .control(gpui_kit::accesskit::Role::Button, "Promote to task", t)
                .flex_none()
                .whitespace_nowrap()
                .py(px(2.))
                .px(px(6.))
                .rounded(px(5.))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_secondary)
                .cursor_pointer()
                .hover(move |this| this.bg(hover_bg).text_color(hover))
                .managed_tooltip(|window, cx| Tooltip::new("Promote to a standalone task").build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ComposerEvent::PromoteSideThread);
                }))
                .child("Promote")
        });
        let no_flow_pill = look.flow_off_pill.clone().map(|label| {
            let bounds = self.flow_bounds.clone();
            let hover_bg = t.surface_hover;
            let hover_text = t.text_secondary;
            let tip = if label.starts_with('→') {
                "Will turn off flow after this turn · Click to change"
            } else {
                "Flow is off (single agent) · Click to choose a flow"
            };
            h_flex()
                .id("task-composer-no-flow")
                .control(gpui_kit::accesskit::Role::Button, format!("{label} — choose flow"), t)
                .relative()
                .flex_none()
                .gap(px(4.))
                .py(px(2.))
                .px(px(6.))
                .rounded(px(5.))
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.border_subtle)
                .cursor_pointer()
                .text_color(t.text_muted)
                .hover(move |this| this.bg(hover_bg).text_color(hover_text))
                .child(Icon::new(IconName::CircleSlash).size(px(12.)).text_color(t.text_muted))
                .child(div().text_size(px(11.5)).child(label))
                .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .managed_tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ComposerEvent::FlowPicker);
                }))
        });
        // Many chips wrap onto more lines; Promote, Compacting and the ring
        // keep their place at the right (leaving the footer bar uncrowded in
        // narrow columns).
        h_flex()
            .w_full()
            .min_h(px(21.))
            .gap(px(6.))
            .child(h_flex().flex_1().min_w_0().flex_wrap().gap(px(6.)).children(chips).child(add).children(no_flow_pill))
            .children(promote)
            .children(compacting_pill)
            .children(ring)
            .into_any_element()
    }

    /// Ask / Always allow, the model, the mic and send (or Stop).
    fn render_task_bar(&mut self, look: &TaskLook, t: &Tokens, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let permission = look.permission;
        let segments = [Permission::Ask, Permission::AlwaysAllow].map(|option| {
            let selected = option == permission;
            let hover = t.surface_hover;
            div()
                .id(option.label())
                .control(gpui_kit::accesskit::Role::RadioButton, option.label(), t)
                .aria_toggled(gpui_kit::accesskit::Toggled::from(selected))
                .flex_none()
                .py(px(2.))
                .px(px(8.))
                .rounded(px(5.))
                .text_size(px(11.5))
                .whitespace_nowrap()
                .when(selected, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!selected, |this| {
                    this.text_color(t.text_secondary).cursor_pointer().hover(move |this| this.bg(hover)).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            if let Some(look) = &mut this.task {
                                look.permission = option;
                            }
                            cx.emit(ComposerEvent::PermissionPicked(option));
                            cx.notify();
                        },
                    ))
                })
                .child(option.label())
        });
        let switch = h_flex()
            .id("task-composer-permission")
            .role(gpui_kit::accesskit::Role::RadioGroup)
            .aria_label("Permission")
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(6.))
            .bg(t.surface_subtle)
            .children(segments)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.permission_tip[0] = *hovered;
                cx.notify();
            }));
        let fixed = look.model_fixed;
        let model = look.model.clone().map(|(name, logo)| {
            let bounds = self.model_bounds.clone();
            let hover = t.surface_hover;
            let role = if fixed { gpui_kit::accesskit::Role::Label } else { gpui_kit::accesskit::Role::Button };
            h_flex()
                .id("task-composer-model")
                .control(role, format!("Model: {name}"), t)
                .relative()
                .flex_shrink(1.)
                .min_w(px(40.))
                .gap(px(5.))
                .py(px(2.))
                .px(px(6.))
                .rounded(px(6.))
                .when(!fixed, |this| this.cursor_pointer().hover(move |this| this.bg(hover)))
                .children(logo.map(|logo| Icon::default().path(logo).size(px(12.)).text_color(t.text_secondary)))
                .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(name))
                .when(!fixed, |this| this.child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted)))
                .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .when(!fixed, |this| {
                    this.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(cx.listener(
                        |_, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            cx.emit(ComposerEvent::ModelPicker);
                        },
                    ))
                })
        });
        // The flow the task runs, on the Agents tab's box (39321's "flow
        // chip"): a pill that opens the flow picker.
        let flow_off = look.flow_off;
        let flow = look.flow.clone().map(|name| {
            let bounds = self.flow_bounds.clone();
            let hover = t.surface_hover;
            let (icon, icon_color, text_color) = if flow_off {
                (IconName::CircleSlash, t.text_muted, t.text_secondary)
            } else {
                // #ff9f0a, the design's orange for flows (the conflict hue).
                (IconName::GitFork, t.git_conflict, t.text)
            };
            h_flex()
                .id("task-composer-flow")
                .control(gpui_kit::accesskit::Role::Button, format!("Flow: {name}"), t)
                .relative()
                .flex_none()
                .gap(px(5.))
                .pt(px(3.))
                .pb(px(3.))
                .pl(px(7.))
                .pr(px(8.))
                .rounded(px(6.))
                .bg(t.surface_subtle)
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .child(Icon::new(icon).size(px(13.)).text_color(icon_color))
                .child(div().whitespace_nowrap().text_size(px(12.)).text_color(text_color).child(name))
                .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_muted))
                .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ComposerEvent::FlowPicker);
                }))
        });
        let listening = self.is_dictating();
        #[cfg(feature = "voice")]
        let (danger, mic_hover) = (t.red, t.surface_subtle);
        #[cfg(feature = "voice")]
        let mic = div()
            .id("task-composer-mic")
            .control(gpui_kit::accesskit::Role::Button, if listening { "Stop dictating" } else { "Dictate" }, t)
            .flex_none()
            .size(px(22.))
            // The design's bar gives the mic its 14px icon's width; the
            // bigger hover target spills 4px each side, so the model pill
            // keeps its full name.
            .mx(px(-4.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .map(|mic| {
                if listening {
                    mic.bg(with_alpha(danger, 0x26)).child(Icon::new(IconName::Mic).size(px(14.)).text_color(danger))
                } else {
                    mic.hover(move |this| this.bg(mic_hover)).child(Icon::new(IconName::Mic).size(px(14.)).text_color(t.text_secondary))
                }
            })
            .managed_tooltip(move |window, cx| {
                Tooltip::new(if listening { "Stop dictating" } else { "Dictate · or hold" })
                    .key_binding((!listening).then(|| Keystroke::parse("ctrl-space").ok().map(Kbd::new)).flatten())
                    .build(window, cx)
            })
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_dictation(window, cx)
            }));
        let can_send = listening || self.has_content();
        // While the task works Stop shows, with Send beside it once something is typed.
        let buttons = task_buttons(self.busy, can_send);
        let stop = buttons.stop.then(|| {
            div()
                .id("task-composer-stop")
                .control(gpui_kit::accesskit::Role::Button, "Stop", t)
                .flex_none()
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .map(|stop| if buttons.send { stop.bg(t.surface_active) } else { stop.bg(t.primary) })
                .child(div().size(px(9.)).rounded(px(2.)).bg(if buttons.send { t.text } else { t.on_primary }))
                .cursor_pointer()
                .hover(|this| this.opacity(0.9))
                // Esc asks to stop; the button stops.
                .managed_tooltip_aligned(gpui_kit::component::Placement::Top, gpui_kit::base::Align::End, |window, cx| {
                    Tooltip::new("Stop").build(window, cx)
                })
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ComposerEvent::Stop { ask: false });
                }))
        });
        let btw_active = self.btw_active;
        let send = buttons.send.then(|| {
            div()
                .id("task-composer-send")
                .control(gpui_kit::accesskit::Role::Button, if btw_active { "Fork side thread" } else { "Send" }, t)
                .aria_disabled(!can_send)
                .flex_none()
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .bg(if btw_active { t.purple } else { t.primary })
                .when(btw_active, |this| {
                    this.child(Icon::new(IconName::GitFork).size(px(14.)).text_color(crate::theme::on_color(t.purple)))
                })
                .when(!btw_active, |this| this.child(Icon::new(IconName::ArrowUp).size(px(14.)).text_color(t.on_primary)))
                .when(can_send, |send| send.cursor_pointer().hover(|this| this.opacity(0.9)))
                // Above the button, its right edge on the button's (the panel's
                // edge is right there).
                .managed_tooltip_aligned(gpui_kit::component::Placement::Top, gpui_kit::base::Align::End, move |window, cx| {
                    Tooltip::new(if btw_active { "Fork & Ask" } else { "Send" })
                        .key_binding(Keystroke::parse("enter").ok().map(Kbd::new))
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    #[cfg(feature = "voice")]
                    if this.is_dictating() {
                        this.finish_dictation(true, cx);
                        return;
                    }
                    if this.has_content() {
                        this.submit(false, window, cx);
                    }
                }))
        });
        let bar = h_flex().w_full().h(px(26.)).gap(px(8.)).child(switch).children(flow).children(model).child(div().flex_1());
        #[cfg(feature = "voice")]
        let bar = bar.child(mic);
        bar.children(stop).children(send).into_any_element()
    }

    /// Esc in the task's box: it closes what Ask and Always allow do when
    /// that shows; else, while the task works, it asks to stop it, keeping
    /// any draft (never stops at once: a stray Esc ends no work).
    pub(super) fn task_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.task.is_none() {
            return false;
        }
        let state = KeyState {
            busy: self.busy,
            #[cfg(feature = "voice")]
            dictating: self.is_dictating(),
            ..KeyState::default()
        };
        match task_escape(state, self.permission_tip.contains(&true)) {
            TaskEscape::ClosePopover => {
                self.permission_tip = [false; 2];
                cx.notify();
            }
            TaskEscape::Stop => cx.emit(ComposerEvent::Stop { ask: true }),
            TaskEscape::Ignore => return false,
        }
        true
    }
}

/// A context chip: the file's icon, its name and the lines ("46–48") in
/// blue on a blue tint; × on hover takes it off.
fn task_chip(ix: usize, chip: &Chip, t: &Tokens, cx: &mut Context<Composer>) -> AnyElement {
    let source: ChipSource = chip.source;
    let tooltip = chip.tooltip.clone();
    let lines = chip.lines.as_ref().map(|lines| SharedString::from(lines.trim_start_matches('L').replace('-', "–")));
    let glyph = match (&chip.image, chip.icon) {
        (Some(path), _) if crate::image_cache::is_svg_path(path) => {
            img(path.clone()).flex_none().size(px(14.)).rounded(px(3.)).object_fit(ObjectFit::Cover).into_any_element()
        }
        (Some(path), _) => match crate::image_cache::thumbnail(path, 40, cx) {
            Some(thumb) => img(thumb).flex_none().size(px(14.)).rounded(px(3.)).object_fit(ObjectFit::Cover).into_any_element(),
            None => Icon::new(IconName::Image).size(px(13.)).text_color(t.blue).into_any_element(),
        },
        (None, Some(icon)) => Icon::new(icon).size(px(13.)).text_color(t.blue).into_any_element(),
        (None, None) if chip.path.is_dir() => Icon::new(IconName::Folder).size(px(13.)).text_color(t.blue).into_any_element(),
        (None, None) => Icon::new(IconName::FileText).size(px(13.)).text_color(t.blue).into_any_element(),
    };
    let group = chip.group.clone();
    let (behind, tint) = (t.raised_bg, with_alpha(t.blue, 0x24));
    let name = match &lines {
        Some(lines) => format!("{} {lines}: in the context, Enter takes it off", chip.name),
        None => format!("{}: in the context, Enter takes it off", chip.name),
    };
    h_flex()
        .id(("task-composer-chip", ix))
        .control(gpui_kit::accesskit::Role::Button, name, t)
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            if event.is_keyboard() {
                this.remove_chip(source, cx)
            }
        }))
        .group(group.clone())
        .relative()
        .flex_none()
        .gap(px(5.))
        .py(px(2.))
        .pr(px(7.))
        .pl(px(5.))
        .rounded(px(5.))
        .bg(tint)
        .text_size(px(11.5))
        .text_color(t.blue)
        .child(glyph)
        .child(chip.name.clone())
        .children(lines)
        .child(
            // × over the chip's right end on hover, so the chip keeps the
            // design's width; the box's colour behind the tint covers the
            // text under it.
            div()
                .id(("task-composer-chip-remove", ix))
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .invisible()
                .group_hover(group, |this| this.visible())
                .rounded_r(px(5.))
                .bg(behind)
                .cursor_pointer()
                .child(
                    div()
                        .h_full()
                        .flex()
                        .items_center()
                        .pl(px(3.))
                        .pr(px(4.))
                        .rounded_r(px(5.))
                        .bg(tint)
                        .child(Icon::new(IconName::X).size(px(12.)).text_color(t.blue)),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.remove_chip(source, cx)
                })),
        )
        .managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .into_any_element()
}

/// What Ask and Always allow do, over the box while the switch is hovered,
/// with "Applies to this task · Change the default" under them.
fn render_permission_tip(external_cli: bool, t: &Tokens, cx: &mut Context<Composer>) -> AnyElement {
    let row = |option: Permission| {
        h_flex()
            .w_full()
            .items_start()
            .gap(px(8.))
            .child(
                div().flex_none().w(px(86.)).text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(option.label()),
            )
            .child(div().flex_1().min_w_0().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(option.about()))
    };
    let link = t.blue;
    let card = v_flex()
        .id("task-composer-permission-tip")
        .w(px(300.))
        .rounded(px(10.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .shadow(vec![t.drop_shadow(12., 32., 0xb0)])
        .overflow_hidden()
        .child(
            v_flex()
                .w_full()
                .gap(px(8.))
                .pt(px(10.))
                .px(px(12.))
                .pb(px(11.))
                .child(row(Permission::Ask))
                .child(row(Permission::AlwaysAllow))
                .when(external_cli, |this| {
                    this.child(
                        div()
                            .w_full()
                            .pt(px(6.))
                            .border_t_1()
                            .border_color(t.border_subtle)
                            .text_size(px(11.5))
                            .line_height(px(16.))
                            .text_color(t.text_muted)
                            .child("External ACP CLIs enforce their own tool policy and don't run Dove's Guards or Hold."),
                    )
                }),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .pt(px(7.))
                .px(px(12.))
                .pb(px(8.))
                .bg(t.shade(0x26))
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Applies to this task"))
                .child(div().flex_1())
                .child(
                    div()
                        .id("task-composer-change-default")
                        .control(gpui_kit::accesskit::Role::Link, "Change the default", t)
                        .text_size(px(11.5))
                        .text_color(link)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .child("Change the default")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.permission_tip = [false; 2];
                            cx.emit(ComposerEvent::ChangeDefaultPermission);
                            cx.notify();
                        })),
                ),
        );
    // Above the box, its left edge on the switch's. The wrapper reaches
    // down over the switch's top edge, so the pointer crosses from one to
    // the other without leaving both. The wrapper, not the card, keeps the
    // pointer from what lies under it: a card that did would hide its
    // wrapper's hover, close as the pointer entered it and let the click
    // land on the chat beneath (a guard's Stop).
    div()
        .id("task-composer-permission-tip-area")
        .absolute()
        .left(px(11.))
        .bottom(px(28.))
        .pb(px(13.))
        .occlude()
        .child(card)
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            this.permission_tip[1] = *hovered;
            cx.notify();
        }))
        .into_any_element()
}
