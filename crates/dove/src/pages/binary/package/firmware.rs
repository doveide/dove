//! Raw firmware asking for its CPU and load address first (state 18's
//! "firmware.bin · raw · asks for CPU and base"): an image with no header
//! to say what runs it is read only at the CPU and address the user gives
//! (`apple_firmware` `select` with `arch` and `base`). Nothing is guessed.

use std::rc::Rc;

use dove_binary::wire::firmware::{self, Cpu, Selected};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Kind, contents::call, parts};
use crate::{
    binary::session::{BinaryKey, BinarySession, Page, Shown, Stop},
    pages::binary::document::{Crumb, Document, DocumentId, DocumentView, Kind as DocumentKind},
    theme::tokens,
};

pub const KIND: DocumentKind = DocumentKind { name: Kind::Firmware.name(), open };

fn open(id: &DocumentId, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let doc = cx.new(|cx| FirmwareDocument::new(session.clone(), id.binary, window, cx));
    Some(Rc::new(doc))
}

pub struct FirmwareDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    cpu: Cpu,
    input: Entity<InputState>,
    error: Option<SharedString>,
    opening: bool,
    focus_handle: FocusHandle,
    task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl FirmwareDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("0x8000000"));
        let subscriptions = vec![cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| match event {
            InputEvent::PressEnter { .. } => this.submit(cx),
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            _ => {}
        })];
        Self {
            session,
            key,
            cpu: Cpu::CortexM,
            input,
            error: None,
            opening: false,
            focus_handle: cx.focus_handle(),
            task: None,
            _subscriptions: subscriptions,
        }
    }

    fn name(&self, cx: &App) -> SharedString {
        self.session.read(cx).get(self.key).map(|binary| binary.name.clone()).unwrap_or_default()
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.opening {
            return;
        }
        let base = match firmware::parse_base(&self.input.read(cx).value()) {
            Ok(base) => base,
            Err(message) => {
                self.error = Some(message.into());
                cx.notify();
                return;
            }
        };
        let Some((client, id)) =
            self.session.read(cx).get(self.key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        self.opening = true;
        cx.notify();
        let arguments = firmware::select_arguments(&id, self.cpu, base);
        let (session, key, name) = (self.session.clone(), self.key, format!("{} at {}", self.name(cx), dove_binary::wire::hex(base)));
        self.task = Some(cx.spawn(async move |this, cx| {
            let selected = call(&client, "apple_firmware", arguments).await.and_then(|reply| Selected::parse(&reply));
            let _ = this.update(cx, |this, cx| {
                this.opening = false;
                match selected {
                    Ok(selected) => {
                        session.update(cx, |session, cx| super::contents::open_on_overview(session, key, selected.binary_id, name, cx))
                    }
                    Err(message) => this.error = Some(message.into()),
                }
                cx.notify();
            });
        }));
    }
}

impl Focusable for FirmwareDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for FirmwareDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId { binary: self.key, kind: KIND.name, key: SharedString::default() }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::Microchip
    }

    fn title(&self, cx: &App) -> SharedString {
        self.name(cx)
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text("Raw firmware")]
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(Page::new(KIND.name))
    }

    /// The CPU and load address card alone, nothing to look up yet
    /// (state 18).
    fn bottomless(&self, _: &App) -> bool {
        true
    }

    fn shown(&self, cx: &App) -> Shown {
        Shown {
            binary: Some(self.key),
            kind: KIND.name,
            title: self.name(cx),
            status: vec!["Raw · needs its CPU and load address".into()],
            ..Shown::default()
        }
    }
}

impl Render for FirmwareDocument {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let cpus = Cpu::ALL.into_iter().enumerate().map(|(ix, cpu)| {
            parts::segment(("binary-firmware-cpu", ix), IconName::Cpu, 11., cpu.label(), self.cpu == cpu, &t).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.cpu = cpu;
                    cx.notify();
                },
            ))
        });
        let title = format!("{} is raw firmware", self.name(cx));
        let card = parts::card("binary-firmware-card", &t)
            .child(parts::notice(
                IconName::Microchip,
                title,
                "Nothing in it says which CPU runs it or where it loads. Choose its CPU and enter its load address; Dove reads it from there and never guesses either.",
                &t,
            ))
            .child(h_flex().w_full().gap(px(8.)).child(div().text_size(px(12.)).text_color(t.text_muted).child("CPU")).child(div().flex_1()).child(parts::switch(&t).children(cpus)))
            .child(
                parts::field("binary-firmware-field", focused, &t)
                    .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child("Load address"))
                    .child(div().flex_1().font_family(t.mono_font.clone()).child(Input::new(&self.input).appearance(false).cleanable(false).px_0().py_0().text_size(px(12.)).text_color(t.text))),
            )
            .when_some(self.error.clone(), |card, error| card.child(div().text_size(px(11.5)).text_color(t.red).child(error)))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(parts::button("binary-firmware-open", "Open", true, &t).text_color(t.chrome_bg).on_click(cx.listener(|this, _, _, cx| this.submit(cx))))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(if self.opening { "Reading…" } else { "" })),
            );
        div()
            .id("binary-firmware")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.))
            .child(card)
    }
}
