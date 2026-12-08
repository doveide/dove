//! Drawing the composer, sized and coloured as the frames are (explicit
//! px, colours from [`Tokens`]): a steer box here, the agents panel's
//! chat box in `task_look`.

use std::{f32::consts::PI, time::Duration};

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

use super::{COMPOSER_CONTEXT, Chip, Composer, SteerBox, keys, voice};
use crate::{
    motion,
    kit::Control as _,
    panes::file_icon,
    theme::{Tokens, tokens},
};

/// One breath of the recording dot.
const PULSE: Duration = Duration::from_millis(1400);

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        self.sync_keys(window, cx);
        let focus = self.focus.clone();
        let root = v_flex()
            .w_full()
            .key_context(COMPOSER_CONTEXT)
            .when(self.dictation.is_some(), |this| this.track_focus(&focus))
            .capture_action(cx.listener(Self::paste))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed));
        let mentions = self.render_mentions(&t, cx);
        match self.steer_box {
            Some(look) => {
                let card = self.render_steer(look, &t, cx);
                root.gap(px(6. * look.scale)).children(mentions).child(card)
            }
            None => {
                let task = self.render_task(&t, window, cx);
                root.children(mentions).child(task)
            }
        }
    }
}

impl Composer {
    /// A steer box: chips (or the live dictation row) over one row of the
    /// prompt, the paperclip, the mic and send.
    fn render_steer(&mut self, look: SteerBox, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let k = look.scale;
        let dictating = self.dictation.as_ref();
        let top = match dictating {
            Some(_) => Some(self.render_live(t, cx)),
            None => self.render_chips(t, cx),
        };
        let prompt = if dictating.is_some() {
            self.render_dictated(t, cx)
        } else {
            // The editor's own 4px inset lines the text up with the padding.
            div()
                .w_full()
                .mx(px(-4.))
                .child(Textarea::new(&self.input).appearance(false).xsmall().text_size(px(13. * k)))
                .into_any_element()
        };
        let button = |id: &'static str| {
            div()
                .id(id)
                .size(px(26. * k))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8. * k))
        };
        let quiet = t.pill_bg.opacity(0.8);
        let hover = t.hover_bg;
        let paperclip = dictating.is_none().then(|| {
            button("composer-attach")
                .control(gpui_kit::accesskit::Role::Button, "Attach files", t)
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .child(Icon::new(IconName::Paperclip).size(px(14. * k)).text_color(t.text_secondary))
                .managed_tooltip(|window, cx| Tooltip::new("Attach files").build(window, cx))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_files(cx)))
        });
        let danger = t.danger;
        let listening = dictating.is_some();
        let mic = button("composer-mic").cursor_pointer().control(gpui_kit::accesskit::Role::Button, if listening { "Stop dictating" } else { "Dictate" }, t);
        let mic = if listening {
            mic.bg(danger.opacity(0.15))
                .border_1()
                .border_color(danger.opacity(0.5))
                .hover(move |this| this.bg(danger.opacity(0.22)))
                .child(Icon::new(IconName::Mic).size(px(14. * k)).text_color(danger))
        } else {
            mic.hover(move |this| this.bg(hover))
                .child(Icon::new(IconName::Mic).size(px(14. * k)).text_color(t.text_secondary))
        }
        .managed_tooltip(move |window, cx| {
            Tooltip::new(if listening { "Stop dictating" } else { "Dictate · or hold" })
                .key_binding((!listening).then(|| Keystroke::parse("ctrl-space").ok().map(Kbd::new)).flatten())
                .build(window, cx)
        })
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_dictation(window, cx)));
        let can_send = self.can_send && (listening || self.has_content());
        let steers = self.send_kind() == keys::SendKind::Steer;
        let enter = self.key_hints.send.clone();
        let send = button("composer-send")
            .control(gpui_kit::accesskit::Role::Button, if steers { "Steer" } else { "Send" }, t)
            .aria_disabled(!can_send)
            .bg(t.primary)
            .child(Icon::new(IconName::ArrowUp).size(px(14. * k)).text_color(t.on_primary))
            .when(!self.can_send, |send| send.opacity(0.45))
            .when(can_send, |send| {
                send.cursor_pointer()
                    .hover(|this| this.opacity(0.9))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        if this.dictation.is_some() {
                            this.finish_dictation(true, cx);
                        } else {
                            this.submit(this.busy, window, cx);
                        }
                    }))
            })
            .managed_tooltip(move |window, cx| {
                Tooltip::new(if steers { "Steer" } else { "Send" }).key_binding(enter.clone().map(Kbd::new)).build(window, cx)
            });
        let row = h_flex()
            .w_full()
            .items_end()
            .gap(px(6. * k))
            .children(look.icon.map(|(icon, color)| {
                div()
                    .flex_none()
                    .h(px(26. * k))
                    .flex()
                    .items_center()
                    .pr(px(2. * k))
                    .child(Icon::new(icon).size(px(14. * k)).text_color(color(t)))
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(26. * k))
                    .flex()
                    .items_center()
                    .child(prompt),
            )
            .children(paperclip)
            .child(mic)
            .child(send);
        let accent = t.accent;
        // No drop target of its own: the view around it (the chat, the
        // watch view's column) takes drops anywhere and shows the one
        // highlight.
        v_flex()
            .id("composer-card")
            .w_full()
            .gap(px(8. * k))
            .when(look.framed, |card| {
                card.py(px(6. * k))
                    .pl(px(12. * k))
                    .pr(px(6. * k))
                    .rounded(px(12. * k))
                    .map(|card| {
                        if listening {
                            card.border(px(1.5)).border_color(accent.opacity(0.5)).bg(t.panel_bg).shadow(vec![BoxShadow {
                                color: accent.opacity(0.19),
                                offset: point(px(0.), px(0.)),
                                blur_radius: px(18.),
                                spread_radius: px(0.),
                                inset: false,
                            }])
                        } else {
                            card.border_1().border_color(t.border_strong).bg(quiet)
                        }
                    })
                    .when(top.is_some(), |card| card.pt(px(9. * k)))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if this.dictation.is_none() {
                        this.input.focus_handle(cx).focus(window, cx);
                    }
                }),
            )
            .children(top)
            .child(row)
            .into_any_element()
    }

    /// The `@name` offers while an `@` is typed first, and the slash
    /// commands while a `/` is.
    fn render_mentions(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.slash_matches.is_empty() {
            return Some(self.render_slash(t, cx));
        }
        if self.mention_matches.is_empty() {
            return None;
        }
        let hover = t.hover_bg;
        let pills = self.mention_matches.iter().enumerate().map(|(ix, name)| {
            let picked = name.clone();
            div()
                .id(("composer-mention", ix))
                .control(gpui_kit::accesskit::Role::Button, format!("Mention @{name}"), t)
                .flex_none()
                .px(px(8.))
                .py(px(2.))
                .rounded(px(20.))
                .bg(t.raised_bg)
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .text_color(t.text_secondary)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(SharedString::from(format!("@{name}")))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.complete_mention(picked.clone(), window, cx)
                }))
        });
        Some(h_flex().w_full().gap(px(6.)).flex_wrap().children(pills).into_any_element())
    }

    /// A pill per slash command `/` starts: `/resume  Resume an earlier chat`.
    fn render_slash(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let hover = t.hover_bg;
        let pills = self.slash_matches.iter().enumerate().map(|(ix, (name, about))| {
            let picked: &'static str = name;
            h_flex()
                .id(("composer-slash", ix))
                .control(gpui_kit::accesskit::Role::Button, format!("/{name}: {about}"), t)
                .flex_none()
                .gap(px(8.))
                .px(px(8.))
                .py(px(2.))
                .rounded(px(20.))
                .bg(t.raised_bg)
                .text_size(px(11.5))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_color(t.text_secondary)
                        .child(SharedString::from(format!("/{name}"))),
                )
                .child(div().text_color(t.text_muted).child(*about))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.complete_slash(picked, window, cx)))
        });
        h_flex().w_full().gap(px(6.)).flex_wrap().children(pills).into_any_element()
    }

    /// Pinned file and selection chips, then attachments, then "+".
    fn render_chips(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.chips.is_empty() {
            return None;
        }
        let chips: Vec<AnyElement> = self
            .chips
            .iter()
            .enumerate()
            .map(|(ix, chip)| self.render_chip(ix, chip, t, cx))
            .collect();
        let hover = t.pill_bg;
        let add = div()
            .id("composer-chip-add")
            .control(gpui_kit::accesskit::Role::Button, "Attach files", t)
            .w(px(22.))
            .h(px(20.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(Icon::new(IconName::Plus).size(px(12.)).text_color(t.text_muted))
            .managed_tooltip(|window, cx| Tooltip::new("Attach files").build(window, cx))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_files(cx)));
        Some(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(6.))
                .children(chips)
                .child(add)
                .into_any_element(),
        )
    }

    fn render_chip(&self, ix: usize, chip: &Chip, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let source = chip.source;
        let tooltip = chip.tooltip.clone();
        let remove_bg = t.hover_bg;
        let remove = div()
            .id(("composer-chip-remove", ix))
            .absolute()
            .top(px(-5.))
            .right(px(-5.))
            .size(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(remove_bg)
            .border_1()
            .border_color(t.border_strong)
            .opacity(0.)
            .group_hover(chip.group.clone(), |this| this.opacity(1.))
            .cursor_pointer()
            .child(Icon::new(IconName::X).size(px(9.)).text_color(t.text_secondary))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.remove_chip(source, cx)
            }));
        let glyph = match &chip.image {
            Some(path) => img(path.clone())
                .flex_none()
                .size(px(18.))
                .rounded(px(4.))
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            None => file_icon(&chip.path, t.text_muted, t).size(px(12.)).into_any_element(),
        };
        let name = match &chip.lines {
            Some(lines) => format!("{} {lines}: in the context, Enter takes it off", chip.name),
            None => format!("{}: in the context, Enter takes it off", chip.name),
        };
        h_flex()
            .id(("composer-chip", ix))
            .control(gpui_kit::accesskit::Role::Button, name, t)
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.is_keyboard() {
                    this.remove_chip(source, cx)
                }
            }))
            .group(chip.group.clone())
            .relative()
            .flex_none()
            .gap(px(if chip.image.is_some() { 6. } else { 5. }))
            .py(px(2.))
            .pl(px(if chip.image.is_some() { 2. } else { 5. }))
            .pr(px(7.))
            .rounded(px(6.))
            .bg(t.pill_bg)
            .child(glyph)
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .child(chip.name.clone()),
            )
            .when_some(chip.lines.clone(), |this, lines| {
                this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(lines))
            })
            .child(remove)
            .managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .into_any_element()
    }

    /// The live row while dictating: the recording dot, "Listening", the
    /// clock, the waveform and where the speech goes (or the download).
    fn render_live(&self, t: &Tokens, cx: &App) -> AnyElement {
        let Some(dictation) = &self.dictation else {
            return div().into_any_element();
        };
        let danger = t.danger;
        let dot = div()
            .flex_none()
            .size(px(9.))
            .rounded_full()
            .bg(danger)
            .shadow(vec![BoxShadow {
                color: danger.opacity(0.667),
                offset: point(px(0.), px(0.)),
                blur_radius: px(6.),
                spread_radius: px(0.),
                inset: false,
            }]);
        let pulse = motion::duration(PULSE, cx);
        let dot = if pulse.is_zero() || dictation.finishing {
            dot.into_any_element()
        } else {
            dot.with_animation("composer-rec", Animation::new(pulse).repeat(), |dot, t| {
                dot.opacity(0.55 + 0.45 * (t * PI).cos().abs())
            })
            .into_any_element()
        };
        let bars = dictation.wave.bars().map(|level| {
            div()
                .flex_none()
                .w(px(3.))
                .h(px(voice::bar_height(level)))
                .rounded(px(1.5))
                .bg(if level >= voice::SPEAKING { t.accent } else { t.line_number })
        });
        let right: SharedString = match dictation.download {
            Some((done, total)) => voice::download_label(done, total),
            None => SharedString::new_static("local Whisper · offline"),
        };
        h_flex()
            .w_full()
            .gap(px(10.))
            .child(dot)
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(if dictation.finishing { "Transcribing" } else { "Listening" }),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(voice::clock(dictation.started.elapsed())),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h(px(28.))
                    .gap(px(3.))
                    .overflow_hidden()
                    .children(bars),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(t.line_number)
                    .child(right),
            )
            .into_any_element()
    }

    /// What's typed, then the partial transcript in muted ink, then the caret.
    pub(super) fn render_dictated(&self, t: &Tokens, cx: &App) -> AnyElement {
        let typed = self.input.read(cx).value();
        let partial = self.dictation.as_ref().map_or("", |dictation| dictation.partial.trim());
        let joined = voice::join(&typed, partial);
        let muted_from = typed.len().min(joined.len());
        let text = StyledText::new(SharedString::from(joined.clone())).with_highlights([(
            muted_from..joined.len(),
            HighlightStyle { color: Some(t.text_muted), ..HighlightStyle::default() },
        )]);
        h_flex()
            .w_full()
            .items_end()
            .min_h(px(20.))
            .text_size(px(13.5))
            .text_color(t.text)
            .child(div().min_w_0().child(text))
            .child(div().flex_none().mb(px(2.)).w(px(1.5)).h(px(17.)).bg(t.accent))
            .into_any_element()
    }
}
