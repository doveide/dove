//! Go to an address (state 12; G in the Binary view, Ctrl K's "Go to
//! address…"): a field that takes names, addresses, file offsets and sums
//! like `detect_encoding + 0x52`, and shows what is at the place it
//! resolves to (`cmp rax, -1 · detect_encoding, line 10 · .text`) before
//! Enter goes there. Places outside the file say so.
//!
//! The typed text is read by `dove_binary::wire::resolve`; names are found
//! with `find_function` (symbols, exports, imports and saved names), file
//! offsets go through the file's segment table (`inspect_artifact`).

use std::{collections::HashMap, rc::Rc, time::Duration};

use dove_binary::{
    Client,
    wire::{
        self, BinaryRef,
        decompile::{Decompilation, Decompile, Evidence, Step},
        instructions::{FunctionAt, FunctionExtent, Instruction, InstructionPage, InstructionsAt},
        overview::{self, Summary},
        resolve::{self, Layout, Resolved},
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{assembly::format, code::fetch, menu};
use crate::{
    binary::session::{BinaryKey, BinarySession, Place},
    theme::{Tokens, tokens, with_alpha},
};

/// The dialog's width (state 12's cell).
const WIDTH: f32 = 480.;
/// How long typing pauses before the text is resolved.
const PAUSE: Duration = Duration::from_millis(120);
/// The most instructions decoded from a function's start to find the one
/// holding an address.
const MOST_INSTRUCTIONS: usize = 64 * 32;

/// The open dialog and the window it is over.
struct Open {
    window: AnyWindowHandle,
    view: Entity<GoTo>,
    restore: Option<FocusHandle>,
}

#[derive(Default)]
struct OpenGoTo(Option<Open>);

impl Global for OpenGoTo {}

/// Open the dialog over `window` for the active binary of `session`.
pub fn open(session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) {
    let Some(key) = session.read(cx).active().map(|binary| binary.key) else { return };
    close(cx);
    let restore = window.focused(cx);
    let view = cx.new(|cx| GoTo::new(session.clone(), key, window, cx));
    view.update(cx, |view, cx| view.input.update(cx, |input, cx| input.focus(window, cx)));
    cx.set_global(OpenGoTo(Some(Open { window: window.window_handle(), view, restore })));
    cx.refresh_windows();
}

/// Close the dialog; focus goes back where it was.
pub fn close(cx: &mut App) {
    let Some(open) = cx.try_global::<OpenGoTo>().and_then(|open| open.0.as_ref()).map(|open| (open.window, open.restore.clone())) else {
        return;
    };
    cx.set_global(OpenGoTo::default());
    let (window, restore) = open;
    cx.defer(move |cx| {
        if let Some(restore) = restore {
            let _ = window.update(cx, |_, window, cx| restore.focus(window, cx));
        }
    });
    cx.refresh_windows();
}

/// Whether the dialog is open over `window`.
pub fn is_open(window: &Window, cx: &App) -> bool {
    cx.try_global::<OpenGoTo>().and_then(|open| open.0.as_ref()).is_some_and(|open| open.window == window.window_handle())
}

/// The dialog over `window`, when it is open there; the workspace draws it.
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let open = cx.try_global::<OpenGoTo>()?.0.as_ref().filter(|open| open.window == window.window_handle())?;
    let view = open.view.clone();
    Some(
        div()
            .id("binary-goto-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .justify_center()
            .items_start()
            .pt(crate::shell::top_bar::HEIGHT + px(8.))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| close(cx))
            .child(crate::motion::pop_in("binary-goto-in", view, -5., cx))
            .into_any_element(),
    )
}

/// What the dialog shows under the field.
#[derive(Clone, Debug, PartialEq)]
enum Hit {
    /// Nothing typed.
    Empty,
    /// Resolving; the address once the sum is known.
    Resolving(Option<u64>),
    /// The place and what is there.
    Found { place: Place, preview: SharedString },
    /// Why there is nowhere to go: outside the file, a name nothing has,
    /// text that isn't an address. The address, when there is one.
    Nowhere { address: Option<u64>, message: SharedString },
}

pub struct GoTo {
    session: Entity<BinarySession>,
    key: BinaryKey,
    input: Entity<InputState>,
    hit: Hit,
    /// Enter was pressed before the place was known: go once it is.
    go_when_found: bool,
    /// Names looked up while the dialog is open.
    names: HashMap<String, Option<u64>>,
    layout: Option<Rc<Layout>>,
    focus_handle: FocusHandle,
    _task: Option<Task<()>>,
    _subscription: Subscription,
}

impl GoTo {
    fn new(session: Entity<BinarySession>, key: BinaryKey, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.typed(cx),
            InputEvent::PressEnter { .. } => this.enter(cx),
            InputEvent::Focus | InputEvent::Blur => {}
        });
        Self {
            session,
            key,
            input,
            hit: Hit::Empty,
            go_when_found: false,
            names: HashMap::new(),
            layout: None,
            focus_handle: cx.focus_handle(),
            _task: None,
            _subscription: subscription,
        }
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        self.go_when_found = false;
        let typed = self.input.read(cx).value().to_string();
        if typed.trim().is_empty() {
            self.hit = Hit::Empty;
            self._task = None;
            cx.notify();
            return;
        }
        let expr = match resolve::parse(&typed) {
            Ok(expr) => expr,
            Err(message) => {
                self.hit = Hit::Nowhere { address: None, message: message.into() };
                self._task = None;
                cx.notify();
                return;
            }
        };
        let Some((client, binary_id)) = menu::engine(&self.session, self.key, cx) else {
            self.hit = Hit::Nowhere { address: None, message: "The binary is still opening.".into() };
            cx.notify();
            return;
        };
        self.hit = Hit::Resolving(None);
        cx.notify();
        let x64 = self.session.read(cx).get(self.key).and_then(|binary| binary.facts.as_ref()).is_some_and(|facts| {
            let arch = facts.architecture.to_ascii_lowercase();
            arch == "x64" || arch.contains("x86_64") || arch.contains("x86-64") || arch.contains("amd64")
        });
        let layout = self.layout.clone();
        let known = self.names.clone();
        let executor = cx.background_executor().clone();
        self._task = Some(cx.spawn(async move |this, cx| {
            executor.timer(PAUSE).await;
            let layout = match layout {
                Some(layout) => layout,
                None => match fetch_layout(&client, &binary_id, &executor).await {
                    Ok(layout) => {
                        let layout = Rc::new(layout);
                        let _ = this.update(cx, |this, _| this.layout = Some(layout.clone()));
                        layout
                    }
                    Err(message) => {
                        let _ = this.update(cx, |this, cx| this.show(Hit::Nowhere { address: None, message }, cx));
                        return;
                    }
                },
            };
            // Each name once: a function, a symbol or a saved name; a
            // section's name is the layout's.
            let mut names = known;
            for name in expr.names() {
                if names.contains_key(name) || layout.section_named(name).is_some() {
                    continue;
                }
                let found = find_name(&client, &binary_id, name, &executor).await;
                names.insert(name.to_owned(), found);
            }
            let _ = this.update(cx, |this, _| this.names.extend(names.clone()));
            let resolved = resolve::resolve(&expr, &layout, |name| names.get(name).copied().flatten());
            let address = match resolved {
                Err(message) => {
                    let _ = this.update(cx, |this, cx| this.show(Hit::Nowhere { address: None, message: message.into() }, cx));
                    return;
                }
                Ok(Resolved::Inside { address, .. }) => address,
                Ok(outside) => {
                    let address = match outside {
                        Resolved::Outside { address } => Some(address),
                        _ => None,
                    };
                    let message = outside.message().unwrap_or_default();
                    let _ = this.update(cx, |this, cx| this.show(Hit::Nowhere { address, message: message.into() }, cx));
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| this.show(Hit::Resolving(Some(address)), cx));
            let section = layout.section(address);
            // The section, and whether it holds code.
            let section = section.map(|segment| (wire::text::label(&segment.name), segment.executable));
            let named = |start: u64| names.iter().find(|(_, at)| **at == Some(start)).map(|(name, _)| name.clone());
            let (place, preview) =
                describe(&client, &binary_id, address, section.as_ref().map(|(name, code)| (name.as_str(), *code)), x64, &named, &executor)
                    .await;
            let _ = this.update(cx, |this, cx| this.show(Hit::Found { place, preview: preview.into() }, cx));
        }));
    }

    fn show(&mut self, hit: Hit, cx: &mut Context<Self>) {
        self.hit = hit;
        if self.go_when_found && matches!(self.hit, Hit::Found { .. }) {
            self.enter(cx);
            return;
        }
        cx.notify();
    }

    fn enter(&mut self, cx: &mut Context<Self>) {
        match &self.hit {
            Hit::Found { place, .. } => {
                let (key, place) = (self.key, place.clone());
                self.session.update(cx, |session, cx| session.navigate(key, place, cx));
                close(cx);
            }
            Hit::Resolving(_) => self.go_when_found = true,
            Hit::Empty | Hit::Nowhere { .. } => {}
        }
    }

    fn render_hit(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let (icon, address, line, found) = match &self.hit {
            Hit::Empty => return None,
            Hit::Resolving(address) => (IconName::Cpu, *address, None, false),
            Hit::Found { place, preview } => (IconName::Cpu, place.address, Some(preview.clone()), true),
            Hit::Nowhere { address, message } => (IconName::CircleAlert, *address, Some(message.clone()), false),
        };
        let text = v_flex()
            .min_w_0()
            .gap(px(2.))
            .children(address.map(|address| {
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.5))
                    .text_color(if found || matches!(self.hit, Hit::Resolving(_)) { t.blue } else { t.text_muted })
                    .child(wire::hex(address))
            }))
            .children(
                line.filter(|line| !line.is_empty())
                    .map(|line| div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(line)),
            );
        Some(
            h_flex()
                .id("binary-goto-hit")
                .w_full()
                .gap(px(8.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(t.veil(0x0f))
                .when(found, |row| row.cursor_pointer().on_click(cx.listener(|this, _, _, cx| this.enter(cx))))
                .child(Icon::new(icon).flex_none().size(px(14.)).text_color(t.text_muted))
                .child(text)
                .child(div().flex_1())
                .when(found, |row| row.child(div().flex_none().text_size(px(11.)).text_color(t.text_faint).child("Enter"))),
        )
    }
}

/// The file's segments.
async fn fetch_layout(client: &Client, binary_id: &str, executor: &BackgroundExecutor) -> Result<Layout, SharedString> {
    let reply = fetch::call(client, "inspect_artifact", overview::inspect_arguments(binary_id, 0), executor, |_| {}).await?;
    let summary = Summary::parse(&reply).map_err(SharedString::from)?;
    Ok(Layout::new(&summary))
}

/// The address `name` names: a function or thunk first, then any symbol,
/// then a saved name; exact, then without regard to case.
async fn find_name(client: &Client, binary_id: &str, name: &str, executor: &BackgroundExecutor) -> Option<u64> {
    for ignore_case in [false, true] {
        let arguments = json!({"binary_id": binary_id, "name": name, "ignore_case": ignore_case});
        let Ok(reply) = fetch::call(client, "find_function", arguments, executor, |_| {}).await else { return None };
        if let Some(address) = pick_match(&reply) {
            return Some(address);
        }
    }
    None
}

/// The address `find_function`'s reply names, code first.
fn pick_match(reply: &Value) -> Option<u64> {
    let matches = reply["matches"].as_array().map(Vec::as_slice).unwrap_or_default();
    let code = matches.iter().find(|row| matches!(row["kind"].as_str(), Some("function" | "import_thunk")));
    code.or_else(|| matches.first())
        .and_then(|row| wire::parse_address(&row["address"]))
        .or_else(|| reply["annotated_matches"]["rows"].as_array()?.iter().find_map(|row| wire::parse_address(&row["address"])))
}

/// Where Enter goes for `address`, and the preview line. `section` is the
/// section holding it and whether it holds code; `named` gives the
/// typed name of a function's start (an entry role the C doesn't name,
/// `wWinMain`).
async fn describe(
    client: &Client,
    binary_id: &str,
    address: u64,
    section: Option<(&str, bool)>,
    x64: bool,
    named: &dyn Fn(u64) -> Option<String>,
    executor: &BackgroundExecutor,
) -> (Place, String) {
    let reference = BinaryRef::Id(binary_id.to_owned());
    let at = fetch::call(client, "function_at", FunctionAt { binary: reference.clone(), address }.arguments(), executor, |_| {}).await;
    let extent = at.as_ref().ok().and_then(FunctionExtent::parse).filter(|extent| (extent.start..extent.end).contains(&address));
    let (executable, section) = (section.is_some_and(|(_, code)| code), section.map(|(name, _)| name));
    let instruction = match (&extent, executable) {
        (Some(extent), _) => instruction_in(client, binary_id, extent.start, address, executor).await,
        (None, true) => decode(client, binary_id, address, 1, executor).await.ok().and_then(|page| page.instructions.into_iter().next()),
        (None, false) => None,
    };
    let instruction_text = instruction.as_ref().map(|instruction| {
        let shown = format::Shown {
            text: &instruction.text,
            address: instruction.address,
            size: instruction.size,
            x64,
            target: instruction.target.as_ref().map(|target| target.address),
            target_name: instruction.target.as_ref().and_then(|target| target.name.as_deref()),
        };
        format::text(&format::runs(&shown, &|_| None))
    });
    let Some(extent) = extent else {
        let place = Place { function: None, address: Some(address), name: None };
        return (place, resolve::preview(instruction_text.as_deref(), None, None, section));
    };
    let (name, line) = match whole_c(client, binary_id, extent.start, executor).await {
        // An instruction no line cites (a compare) reads in the line it
        // feeds (state 12's "cmp rax, -1 · detect_encoding, line 10").
        Some(c) => {
            (c.annotated_name.clone().or(c.name.clone()), c.line_citing(address).or_else(|| c.line_near(address)).map(|line| line + 1))
        }
        None => (None, None),
    };
    let name = name.or(extent.name.clone()).or_else(|| named(extent.start)).unwrap_or_else(|| format!("sub_{:x}", extent.start));
    let preview = resolve::preview(instruction_text.as_deref(), Some(&name), line, section);
    (Place { function: Some(extent.start), address: Some(address), name: Some(name.into()) }, preview)
}

async fn decode(
    client: &Client,
    binary_id: &str,
    address: u64,
    count: usize,
    executor: &BackgroundExecutor,
) -> Result<InstructionPage, SharedString> {
    let arguments = InstructionsAt { binary_id: binary_id.to_owned(), address, count }.arguments();
    let reply = fetch::call(client, "instructions_at", arguments, executor, |_| {}).await?;
    Ok(InstructionPage::parse(&reply))
}

/// The instruction holding `address`, decoded from the function's start
/// (an address inside an instruction shows the instruction it is in).
async fn instruction_in(client: &Client, binary_id: &str, start: u64, address: u64, executor: &BackgroundExecutor) -> Option<Instruction> {
    let mut from = start;
    let mut decoded = 0;
    while decoded < MOST_INSTRUCTIONS {
        let page = decode(client, binary_id, from, InstructionsAt::MAX_COUNT, executor).await.ok()?;
        if let Some(found) = page.instructions.iter().find(|instruction| instruction.contains(address)) {
            return Some(found.clone());
        }
        decoded += page.instructions.len();
        match page.next_address {
            Some(next) if next > from && next <= address => from = next,
            _ => break,
        }
    }
    decode(client, binary_id, address, 1, executor).await.ok()?.instructions.into_iter().next()
}

/// The function's C, for its name and the line citing an address.
async fn whole_c(client: &Client, binary_id: &str, start: u64, executor: &BackgroundExecutor) -> Option<Decompilation> {
    let mut request = Decompile::new(BinaryRef::Id(binary_id.to_owned()), start);
    request.evidence = Evidence::Lines;
    let mut whole: Option<Decompilation> = None;
    loop {
        match request.read(client.call("decompile", request.arguments()).await) {
            Step::Page(page) => {
                let next = request.next_page(&page);
                match whole.as_mut() {
                    Some(whole) => whole.append(*page).ok()?,
                    None => whole = Some(*page),
                }
                match next {
                    Some(next) => request = next,
                    None => return whole,
                }
            }
            Step::Again { after_ms, .. } => executor.timer(Duration::from_millis(after_ms)).await,
            Step::Failed(_) => return whole,
        }
    }
}

impl Focusable for GoTo {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for GoTo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let hit = self.render_hit(&t, cx);
        let field =
            h_flex()
                .w_full()
                .h(px(34.))
                .gap(px(8.))
                .px(px(10.))
                .rounded(px(8.))
                .bg(gpui_kit::black().opacity(0.25))
                .border_1()
                .border_color(with_alpha(t.blue, 0x80))
                .child(Icon::new(IconName::MapPin).flex_none().size(px(14.)).text_color(t.text_muted))
                .child(div().flex_1().min_w_0().font_family(t.mono_font.clone()).child(
                    Input::new(&self.input).appearance(false).cleanable(false).px_0().py_0().text_size(px(12.5)).text_color(t.text),
                ));
        v_flex()
            .id("binary-goto")
            .key_context("BinaryGoTo")
            .track_focus(&self.focus_handle)
            .w(px(WIDTH))
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(10.))
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.veil(0x12))
            .shadow(vec![t.drop_shadow(12., 32., 0xb0)])
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(|event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                    close(cx);
                }
            })
            .child(field)
            .children(hit)
            .child(
                div()
                    .w_full()
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .text_color(t.text_muted)
                    .child("Takes names, addresses, file offsets and sums like base + offset. Addresses outside the file say so."),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_name_prefers_code_then_symbols_then_saved_names() {
        // Hand-written, in find_function's shape: an import slot only.
        let import = json!({"matches": [{"address": "0x180002008", "kind": "import", "name": "CreateFileW", "section": ".rdata"}]});
        assert_eq!(pick_match(&import), Some(0x1_8000_2008));
        let both = json!({"matches": [
            {"address": "0x180002010", "kind": "import", "section": ".rdata"},
            {"address": "0x1800010c0", "kind": "import_thunk", "section": ".text"},
        ]});
        assert_eq!(pick_match(&both), Some(0x1_8000_10c0), "the thunk is code");
        let saved = json!({"matches": [], "annotated_matches": {"rows": [{"address": "0x180001000", "name": "detect_encoding", "source": "annotation"}]}});
        assert_eq!(pick_match(&saved), Some(0x1_8000_1000));
        assert_eq!(pick_match(&json!({"matches": []})), None);
    }
}
