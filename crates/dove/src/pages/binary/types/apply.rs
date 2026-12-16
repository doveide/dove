//! "Apply to…": where a type goes. A parameter or local of a function (as
//! the C names it: `rcx`, `v3`), a global, or a function's whole
//! prototype; filled in from where you are in the binary.

use dove_binary::wire::{
    apply_type::{Apply, Target},
    parse_address,
};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use crate::{
    kit::{self, Btn, Segmented},
    theme::{Tokens, tokens},
};

/// What the form applies the type to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum What {
    #[default]
    Variable,
    Global,
    Prototype,
}

impl What {
    const ALL: [What; 3] = [What::Variable, What::Global, What::Prototype];

    fn label(self) -> &'static str {
        match self {
            What::Variable => "A parameter or local",
            What::Global => "A global",
            What::Prototype => "A function's prototype",
        }
    }
}

/// The form's answer.
pub enum ApplyEvent {
    Apply(Apply),
    Cancel,
}

/// Where the form starts: the type, and the place you were at.
pub struct Start {
    /// The type as C names it (`struct FILE_STATE`).
    pub ty: String,
    /// The function you were in.
    pub function: Option<(u64, String)>,
    /// The address selected there.
    pub address: Option<u64>,
    /// The ABI's first argument register (`rcx`).
    pub first_argument: &'static str,
}

pub struct ApplyForm {
    what: What,
    ty: String,
    function: Option<(u64, String)>,
    /// Where a global goes first: the selection, when it isn't the
    /// function's start.
    global_address: Option<u64>,
    address: Entity<InputState>,
    variable: Entity<InputState>,
    type_text: Entity<InputState>,
    name: Entity<InputState>,
    error: Option<SharedString>,
    busy: bool,
}

impl EventEmitter<ApplyEvent> for ApplyForm {}

impl ApplyForm {
    pub fn new(start: Start, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = |value: String, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        let address = start.function.as_ref().map(|(address, _)| format!("0x{address:x}")).unwrap_or_default();
        let global_address = start.address.filter(|address| start.function.as_ref().is_none_or(|(function, _)| function != address));
        Self {
            what: What::Variable,
            ty: start.ty.clone(),
            function: start.function,
            global_address,
            address: field(address, "0x14000cb80", window, cx),
            variable: field(start.first_argument.to_owned(), "rcx, v3 or rsp-0x20", window, cx),
            type_text: field(format!("{} *", start.ty), "struct NAME *", window, cx),
            name: field(String::new(), "Optional", window, cx),
            error: None,
            busy: false,
        }
    }

    /// The engine refused, or it was applied (`None`).
    pub fn finish(&mut self, error: Option<SharedString>, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = error;
        cx.notify();
    }

    fn set_what(&mut self, what: What, window: &mut Window, cx: &mut Context<Self>) {
        if self.what == what {
            return;
        }
        self.what = what;
        self.error = None;
        let (address, ty) = match what {
            What::Variable => (self.function.as_ref().map(|(address, _)| *address), format!("{} *", self.ty)),
            What::Global => (self.global_address.or(self.function.as_ref().map(|(address, _)| *address)), self.ty.clone()),
            What::Prototype => {
                let name = self.function.as_ref().map_or("f", |(_, name)| name.as_str()).to_owned();
                (self.function.as_ref().map(|(address, _)| *address), format!("void {name}({} *p)", self.ty))
            }
        };
        let address = address.map(|address| format!("0x{address:x}")).unwrap_or_default();
        self.address.update(cx, |input, cx| input.set_value(address, window, cx));
        self.type_text.update(cx, |input, cx| input.set_value(ty, window, cx));
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let read = |input: &Entity<InputState>, cx: &App| input.read(cx).value().trim().to_owned();
        let Some(address) = parse_address(&json!(read(&self.address, cx))) else {
            self.error = Some("Give the address as 0x and hex digits.".into());
            cx.notify();
            return;
        };
        let ty = read(&self.type_text, cx);
        if ty.is_empty() {
            self.error = Some("Write the type.".into());
            cx.notify();
            return;
        }
        let name = Some(read(&self.name, cx)).filter(|name| !name.is_empty());
        let target = match self.what {
            What::Variable => {
                let variable = read(&self.variable, cx);
                if variable.is_empty() {
                    self.error = Some("Name the parameter or local as the C shows it.".into());
                    cx.notify();
                    return;
                }
                Target::Variable { variable, ty, name }
            }
            What::Global => Target::Global { ty, name },
            What::Prototype => Target::Signature(ty),
        };
        self.busy = true;
        self.error = None;
        cx.emit(ApplyEvent::Apply(Apply { address, target }));
        cx.notify();
    }

    fn row(label: &'static str, input: &Entity<InputState>, t: &Tokens) -> Div {
        h_flex().w_full().gap(px(8.)).child(div().flex_none().w(px(64.)).text_size(px(11.5)).text_color(t.text_muted).child(label)).child(
            kit::field(t).flex_1().min_w_0().h(px(24.)).px(px(7.)).child(
                Input::new(input).small().appearance(false).cleanable(false).px_0().font_family(t.mono_font.clone()).text_size(px(11.5)),
            ),
        )
    }
}

impl Render for ApplyForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let selected = What::ALL.iter().position(|what| *what == self.what);
        let mut kinds = Segmented::new("binary-types-apply-what").name("Apply to");
        for what in What::ALL {
            kinds = kinds.item_with(what.label(), None, None, None);
        }
        let kinds = kinds.selected(selected).on_select({
            let this = this.clone();
            move |ix, window, cx| {
                let _ = this.update(cx, |this, cx| this.set_what(What::ALL[ix], window, cx));
            }
        });
        let type_label = if self.what == What::Prototype { "Prototype" } else { "Type" };
        v_flex()
            .id("binary-types-apply")
            .w_full()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(t.veil(0x08))
            .border_1()
            .border_color(t.veil(0x14))
            .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(format!("Apply {} to", self.ty)))
            .child(kinds)
            .child(Self::row("Address", &self.address, &t))
            .when(self.what == What::Variable, |form| form.child(Self::row("Variable", &self.variable, &t)))
            .child(Self::row(type_label, &self.type_text, &t))
            .when(self.what != What::Prototype, |form| form.child(Self::row("Name", &self.name, &t)))
            .children(self.error.clone().map(|error| div().text_size(px(11.5)).line_height(px(16.)).text_color(t.error_text).child(error)))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .justify_end()
                    .child(Btn::new("binary-types-apply-cancel", "Cancel").outline().compact().on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let _ = this.update(cx, |_, cx| cx.emit(ApplyEvent::Cancel));
                        }
                    }))
                    .child(
                        Btn::new("binary-types-apply-go", if self.busy { "Applying…" } else { "Apply" })
                            .primary()
                            .compact()
                            .disabled(self.busy)
                            .on_click(move |_, _, cx| {
                                let _ = this.update(cx, |this, cx| this.submit(cx));
                            }),
                    ),
            )
    }
}
