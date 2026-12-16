//! The ⋯ menu on a function (state 22): its decompilation's IR, SSA and
//! HIR as documents, its diagnostics, its C copied or saved to a file, a
//! function started at the selected address, and the function analysed
//! again.
//!
//! Each needs the decompilation's pin (`decompilation.artifact_id`) and
//! how many diagnostics it has: asked for once per function when its
//! document opens ([`warm`]), so the menu's count is there when it opens.

use std::collections::HashMap;

use dove_binary::{
    Client,
    wire::{
        self, BinaryRef,
        decompile::{Decompile, Evidence, Step},
        ir::{self, Defined, Semantic},
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::*;

use super::{code::fetch, document};
use crate::{
    binary::session::{BinaryKey, BinarySession, Page, Place},
    kit::MenuItem,
    project::NoticeLevel,
    workspace::notify,
};

/// The menu's width (state 22).
pub const WIDTH: f32 = 290.;

/// The engine's largest time budget, for "Analyze this function again".
const AGAIN_BUDGET_MS: u64 = 600_000;

/// What a function's decompilation is pinned as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub binary_id: String,
    pub artifact_id: String,
    /// "Diagnostics N".
    pub diagnostics: Option<usize>,
    /// The function's name: saved, else the engine's.
    pub name: Option<String>,
    /// The C stops at the engine's fixed output limit (2 MB of text).
    pub output_limited: bool,
}

#[derive(Clone)]
enum PinState {
    Loading,
    Ready(Pin),
    Failed,
}

/// The pins asked for, per session, binary and function.
#[derive(Default)]
struct Pins(HashMap<(EntityId, BinaryKey, u64), PinState>);

impl Global for Pins {}

/// The session's client and the binary's engine ID, once it is ready.
pub(crate) fn engine(session: &Entity<BinarySession>, key: BinaryKey, cx: &App) -> Option<(Client, String)> {
    let binary = session.read(cx).get(key)?;
    Some((binary.client.clone()?, binary.binary_id.clone()?))
}

/// The decompilation's pin and diagnostic count, as `decompile` answers
/// them (one byte of C: the engine answers from its saved decompilation).
pub(crate) async fn fetch_pin(
    client: &Client,
    binary_id: &str,
    address: u64,
    budget_ms: u64,
    executor: &BackgroundExecutor,
) -> Result<Pin, SharedString> {
    let arguments = serde_json::json!({
        "binary_id": binary_id,
        "address": wire::hex(address),
        "detail": "full",
        "max_bytes": 1,
        "budget_ms": budget_ms,
    });
    let reply = fetch::call(client, "decompile", arguments, executor, |_| {}).await?;
    let artifact_id = reply["decompilation"]["artifact_id"]
        .as_str()
        .ok_or_else(|| SharedString::from(wire::common::reply_message(&reply, "Dove couldn't decompile this function.")))?;
    let parsed = wire::decompile::Decompilation::parse(&reply);
    Ok(Pin {
        binary_id: binary_id.to_owned(),
        artifact_id: wire::text::raw(artifact_id),
        diagnostics: ir::diagnostic_count(&reply),
        name: parsed.annotated_name.or(parsed.name),
        output_limited: reply["decompilation"]["coverage"]["output_limited"] == true,
    })
}

/// Ask for the pin of the function at `address`, unless it was.
pub fn warm(session: &Entity<BinarySession>, key: BinaryKey, address: u64, cx: &mut App) {
    let slot = (session.entity_id(), key, address);
    if matches!(cx.default_global::<Pins>().0.get(&slot), Some(PinState::Loading | PinState::Ready(_))) {
        return;
    }
    let Some((client, binary_id)) = engine(session, key, cx) else { return };
    cx.global_mut::<Pins>().0.insert(slot, PinState::Loading);
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let pin = fetch_pin(&client, &binary_id, address, wire::common::PREPARE_BUDGET_MS, &executor).await;
        cx.update(|cx| {
            cx.global_mut::<Pins>().0.insert(slot, pin.map_or(PinState::Failed, PinState::Ready));
        });
    })
    .detach();
}

pub(crate) fn pin(session: &Entity<BinarySession>, key: BinaryKey, address: u64, cx: &App) -> Option<Pin> {
    match cx.try_global::<Pins>()?.0.get(&(session.entity_id(), key, address))? {
        PinState::Ready(pin) => Some(pin.clone()),
        PinState::Loading | PinState::Failed => None,
    }
}

/// The ⋯ menu of the function at `address` (state 22).
pub fn function_menu(session: &Entity<BinarySession>, key: BinaryKey, address: u64, _: &mut Window, cx: &mut App) -> Vec<MenuItem> {
    warm(session, key, address, cx);
    let count = pin(session, key, address, cx).and_then(|pin| pin.diagnostics);
    let ready = engine(session, key, cx).is_some();
    let mut items: Vec<MenuItem> = Semantic::ALL
        .into_iter()
        .map(|semantic| {
            let session = session.clone();
            MenuItem::new(format!("Show {}", semantic.title()))
                .icon(IconName::Layers)
                .icon_size(14.)
                .disabled(!ready)
                .on_select(move |_, cx| show_semantic(&session, key, address, semantic, cx))
        })
        .collect();
    let diagnostics = {
        let session = session.clone();
        MenuItem::new("Diagnostics")
            .icon(IconName::TriangleAlert)
            .icon_size(11.2)
            .disabled(!ready)
            .on_select(move |_, cx| show_diagnostics(&session, key, address, cx))
    };
    items.push(match count {
        Some(count) => diagnostics.count(count.to_string()),
        None => diagnostics,
    });
    items.push(MenuItem::separator());
    let copy = session.clone();
    items.push(
        MenuItem::new("Copy as C")
            .icon(IconName::Copy)
            .icon_size(12.13)
            .disabled(!ready)
            .on_select(move |window, cx| copy_c(&copy, key, address, window, cx)),
    );
    let export = session.clone();
    items.push(
        MenuItem::new("Export C\u{2026}")
            .icon(IconName::FileOutput)
            .icon_size(14.)
            .disabled(!ready)
            .on_select(move |window, cx| export_c(&export, key, address, window, cx)),
    );
    items.push(MenuItem::separator());
    let define = session.clone();
    items.push(
        MenuItem::new("Create a function here")
            .icon(IconName::SquareFunction)
            .icon_size(14.)
            .disabled(!ready)
            .on_select(move |window, cx| create_function(&define, key, address, window, cx)),
    );
    let again = session.clone();
    items.push(
        MenuItem::new("Analyze this function again")
            .icon(IconName::RefreshCw)
            .icon_size(14.)
            .disabled(!ready)
            .on_select(move |window, cx| analyze_again(&again, key, address, window, cx)),
    );
    items
}

/// Open the function's IR, SSA or HIR document.
pub fn show_semantic(session: &Entity<BinarySession>, key: BinaryKey, address: u64, semantic: Semantic, cx: &mut App) {
    let page = Page { kind: document::ir::KIND.name, key: document::ir::page_key(semantic, address) };
    session.update(cx, |session, cx| session.navigate_page(key, page, cx));
}

/// Open the function's diagnostics document.
pub fn show_diagnostics(session: &Entity<BinarySession>, key: BinaryKey, address: u64, cx: &mut App) {
    let page = Page { kind: document::diagnostics::KIND.name, key: wire::hex(address).into() };
    session.update(cx, |session, cx| session.navigate_page(key, page, cx));
}

/// The function's whole C, every page of it, as the engine wrote it.
async fn whole_c(client: &Client, binary_id: &str, address: u64, executor: &BackgroundExecutor) -> Result<String, SharedString> {
    let mut request = Decompile::new(BinaryRef::Id(binary_id.to_owned()), address);
    // Copy needs the text only.
    request.evidence = Evidence::Lines;
    let mut whole: Option<wire::decompile::Decompilation> = None;
    loop {
        match request.read(client.call("decompile", request.arguments()).await) {
            Step::Page(page) => {
                let next = request.next_page(&page);
                match whole.as_mut() {
                    Some(whole) => whole.append(*page)?,
                    None => whole = Some(*page),
                }
                match next {
                    Some(next) => request = next,
                    None => break,
                }
            }
            Step::Again { after_ms, .. } => executor.timer(std::time::Duration::from_millis(after_ms)).await,
            Step::Failed(message) => return Err(message.into()),
        }
    }
    let whole = whole.unwrap_or_default();
    if whole.lines.is_empty() {
        return Err(whole.message.unwrap_or_else(|| "Dove couldn't decompile this function.".to_owned()).into());
    }
    Ok(whole.copy_text())
}

/// Copy as C: the function's C on the clipboard.
pub fn copy_c(session: &Entity<BinarySession>, key: BinaryKey, address: u64, window: &mut Window, cx: &mut App) {
    let Some((client, binary_id)) = engine(session, key, cx) else { return };
    let executor = cx.background_executor().clone();
    window
        .spawn(cx, async move |cx| {
            let text = whole_c(&client, &binary_id, address, &executor).await;
            let _ = cx.update(|window, cx| match text {
                Ok(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    notify(window, cx, NoticeLevel::Success, "Copied the C.");
                }
                Err(message) => notify(window, cx, NoticeLevel::Error, message),
            });
        })
        .detach();
}

/// What Export C… suggests: the function's name and `.c`.
pub fn export_name(function: Option<&str>, address: u64) -> String {
    let name: String = function
        .unwrap_or_default()
        .chars()
        .map(|ch| if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') { ch } else { '_' })
        .collect();
    let name = name.trim_matches(['.', '_']);
    if name.is_empty() { format!("sub_{address:x}.c") } else { format!("{name}.c") }
}

/// Export C…: the function's C, written to a file the user picks.
pub fn export_c(session: &Entity<BinarySession>, key: BinaryKey, address: u64, window: &mut Window, cx: &mut App) {
    let Some((client, binary_id)) = engine(session, key, cx) else { return };
    let Some(binary) = session.read(cx).get(key) else { return };
    let name = binary.place.as_ref().filter(|place| place.function == Some(address)).and_then(|place| place.name.clone());
    let folder = binary.path.parent().map(std::path::PathBuf::from).unwrap_or_else(|| session.read(cx).root(cx));
    let picked = cx.prompt_for_new_path(&folder, Some(&export_name(name.as_deref(), address)));
    let executor = cx.background_executor().clone();
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(path))) = picked.await else { return };
            let written = match whole_c(&client, &binary_id, address, &executor).await {
                Ok(text) => {
                    std::fs::write(&path, text).map_err(|error| SharedString::from(format!("Couldn't write {}: {error}", path.display())))
                }
                Err(message) => Err(message),
            };
            let _ = cx.update(|window, cx| match written {
                Ok(()) => notify(window, cx, NoticeLevel::Success, format!("Saved the C to {}.", path.display())),
                Err(message) => notify(window, cx, NoticeLevel::Error, message),
            });
        })
        .detach();
}

/// Create a function here: a function starts at the address selected in
/// the function (its start when nothing is selected), stated by you.
pub fn create_function(session: &Entity<BinarySession>, key: BinaryKey, address: u64, window: &mut Window, cx: &mut App) {
    let Some((client, binary_id)) = engine(session, key, cx) else { return };
    let at = session
        .read(cx)
        .get(key)
        .and_then(|binary| binary.place.as_ref().filter(|place| place.function == Some(address))?.address)
        .unwrap_or(address);
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            let reply = client.call("define_function", ir::define_arguments(&binary_id, at)).await;
            let _ = cx.update(|window, cx| match Defined::read(&reply) {
                Defined::New => {
                    notify(window, cx, NoticeLevel::Success, format!("A function starts at {} now.", wire::hex(at)));
                    session
                        .update(cx, |session, cx| session.navigate(key, Place { function: Some(at), address: Some(at), name: None }, cx));
                }
                Defined::Already => notify(window, cx, NoticeLevel::Info, format!("A function starts at {} already.", wire::hex(at))),
                Defined::Refused(reason) | Defined::Failed(reason) => notify(window, cx, NoticeLevel::Error, reason),
            });
        })
        .detach();
}

/// What "Analyze this function again" says: the C changed, it still stops
/// at the engine's output limit, or nothing changed.
pub fn again_words(changed: bool, output_limited: bool) -> (NoticeLevel, &'static str) {
    match (changed, output_limited) {
        (true, _) => (NoticeLevel::Success, "Analyzed again. The C changed."),
        (false, true) => (NoticeLevel::Info, "Analyzed again. The C still stops at the engine's output limit, which Dove can't raise."),
        (false, false) => (NoticeLevel::Info, "Analyzed again. Nothing changed."),
    }
}

/// Analyze this function again. The engine's decompilation is
/// deterministic and saved per function: the same graph and the same
/// inputs give the same pin (measured: a 2 s and a 600 s budget give the
/// same one), and no `decompile` argument raises a limit that shapes the C
/// (its output limit is fixed). The one thing a larger budget changes is a
/// function index still being prepared, so this decompiles with the
/// largest budget; a new pin replaces the old one and the open views
/// decompile again. Otherwise it says plainly that nothing changed.
pub fn analyze_again(session: &Entity<BinarySession>, key: BinaryKey, address: u64, window: &mut Window, cx: &mut App) {
    let Some((client, binary_id)) = engine(session, key, cx) else { return };
    let before = pin(session, key, address, cx).map(|pin| pin.artifact_id);
    let slot = (session.entity_id(), key, address);
    let executor = cx.background_executor().clone();
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            let pin = fetch_pin(&client, &binary_id, address, AGAIN_BUDGET_MS, &executor).await;
            let _ = cx.update(|window, cx| match pin {
                Ok(pin) => {
                    let changed = before.as_ref() != Some(&pin.artifact_id);
                    let (level, words) = again_words(changed, pin.output_limited);
                    cx.global_mut::<Pins>().0.insert(slot, PinState::Ready(pin));
                    if changed {
                        reload_views(&session, key, address, window, cx);
                    }
                    notify(window, cx, level, words);
                }
                Err(message) => {
                    cx.global_mut::<Pins>().0.remove(&slot);
                    notify(window, cx, NoticeLevel::Error, message);
                }
            });
        })
        .detach();
}

/// The open documents of the function decompile again.
fn reload_views(session: &Entity<BinarySession>, key: BinaryKey, address: u64, _: &mut Window, cx: &mut App) {
    for panel in super::documents(session, cx) {
        let id = panel.read(cx).id(cx);
        if id.binary != key {
            continue;
        }
        let view = panel.read(cx).document().view();
        if let Ok(function) = view.downcast::<super::FunctionDocument>()
            && function.read(cx).address() == address
        {
            let code = function.read(cx).code().clone();
            code.update(cx, |code, cx| code.reload(cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn analyzing_again_says_what_happened() {
        assert_eq!(again_words(true, false).1, "Analyzed again. The C changed.");
        assert_eq!(again_words(true, true).1, "Analyzed again. The C changed.");
        assert!(again_words(false, true).1.contains("output limit"));
        assert_eq!(again_words(false, false).1, "Analyzed again. Nothing changed.");
    }

    #[test]
    fn export_suggests_the_functions_name() {
        assert_eq!(export_name(Some("detect_encoding"), 0x1_8000_1000), "detect_encoding.c");
        assert_eq!(export_name(Some("CMainWnd::Create"), 0x10), "CMainWnd__Create.c");
        assert_eq!(export_name(Some("..\\..\\evil"), 0x10), "evil.c", "a name never leaves the folder");
        assert_eq!(export_name(None, 0x1_8000_1000), "sub_180001000.c");
        assert_eq!(export_name(Some("???"), 0x20), "sub_20.c");
    }
}
