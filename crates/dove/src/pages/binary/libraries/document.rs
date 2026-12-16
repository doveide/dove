//! The Library functions document (frame C5): the functions whose code is
//! a library function's, matched against the C runtime and the Windows SDK
//! on this computer, each with its name now, the name it becomes, its
//! library and how sure the match is; the checked ones are named in one
//! go. Beside them, names brought in from IDA, Ghidra, a list or debug
//! info, and sent out for IDA, Ghidra or as a list.
//!
//! It fills its editor group: no bottom panel while it is in front.

use dove_binary::wire::{
    interop::{ExportFormat, ImportFormat},
    libsig::Confidence,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    KIND,
    model::{self, Proposal},
    page,
    state::{Io, Libraries, Named, Preview, Stage},
};
use crate::{
    binary::session::{BinaryKey, BinarySession, Shown, Stop},
    kit,
    pages::binary::document::{Crumb, Document, DocumentId},
    project::NoticeLevel,
    theme::{Tokens, tokens, with_alpha},
    workspace::notify,
};

/// What a run matches with (frame C5 on Windows; the libraries the engine
/// finds elsewhere).
const WHAT_IS_MATCHED: &str = if cfg!(windows) {
    "Dove matches this binary's functions with the static libraries of Visual Studio and the Windows SDK on this computer. Nothing is downloaded."
} else {
    "Dove matches this binary's functions with the static libraries installed on this computer (.a files). Nothing is downloaded."
};

/// Why a run had nothing to match with.
const NONE_HERE: &str = if cfg!(windows) {
    "Dove names library functions from the static libraries of Visual Studio and the Windows SDK. Neither is installed here, and nothing is downloaded. Names can still come in from IDA, Ghidra or a list."
} else {
    "Dove names library functions from the static libraries installed on this computer, and none fits this binary. Nothing is downloaded. Names can still come in from IDA, Ghidra or a list."
};

pub struct LibrariesDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    libraries: Entity<Libraries>,
    focus_handle: FocusHandle,
    _observe: Subscription,
}

impl LibrariesDocument {
    pub fn new(session: Entity<BinarySession>, key: BinaryKey, cx: &mut Context<Self>) -> Self {
        let libraries = Libraries::of(&session, cx);
        libraries.update(cx, |libraries, cx| libraries.start(key, false, cx));
        let observe = cx.observe(&libraries, |_, _, cx| cx.notify());
        Self { session, key, libraries, focus_handle: cx.focus_handle(), _observe: observe }
    }

    /// The binary's file name without its extension, for saved files.
    fn stem(&self, cx: &App) -> String {
        let name = self.session.read(cx).get(self.key).map(|binary| binary.name.to_string()).unwrap_or_default();
        std::path::Path::new(&name).file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or(name)
    }

    /// Pick a names file and show what it would bring in.
    fn pick_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Bring in".into()) });
        let (libraries, key) = (self.libraries.clone(), self.key);
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(paths))) = paths.await else { return };
                let Some(path) = paths.into_iter().next() else { return };
                libraries.update(cx, |libraries, cx| libraries.import(key, path, cx));
            })
            .detach();
    }

    fn pick_debug_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        load_debug_info_for(&self.libraries, self.key, window, cx);
    }

    /// Pick where the names go and write them.
    fn pick_export(&mut self, format: Option<ExportFormat>, window: &mut Window, cx: &mut Context<Self>) {
        let suggested = match format {
            // The script's class takes the name of the file picked.
            Some(ExportFormat::GhidraScript) => format!("{}.java", dove_binary::wire::interop::GHIDRA_CLASS),
            Some(format) => format!("{}.{}", self.stem(cx), format.extension()),
            None => format!("{}.map", self.stem(cx)),
        };
        let folder = self.session.read(cx).root(cx);
        let picked = cx.prompt_for_new_path(&folder, Some(&suggested));
        let (libraries, key) = (self.libraries.clone(), self.key);
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(path))) = picked.await else { return };
                let format = format.unwrap_or_else(|| list_format(&path));
                let written = libraries.update(cx, |libraries, cx| libraries.export(key, format, path.clone(), cx));
                let said = written.await;
                let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let _ = cx.update(|window, cx| match said {
                    Ok(count) => notify(window, cx, NoticeLevel::Info, format!("{} saved to {file}.", names(count))),
                    Err(message) => notify(window, cx, NoticeLevel::Error, message),
                });
            })
            .detach();
    }

    // ---- Drawing ----

    fn render_matches(&self, stage: &Stage, io: Option<&Io>, t: &Tokens) -> Stateful<Div> {
        let column = v_flex().id("library-matches").flex_1().min_w_0().h_full().overflow_y_scroll().gap(px(8.)).px(px(20.)).py(px(16.));
        match io {
            Some(io) => column.children(self.render_io(io, t)),
            None => column.children(self.render_stage(stage, t)),
        }
    }

    fn render_stage(&self, stage: &Stage, t: &Tokens) -> Vec<AnyElement> {
        let libraries = self.libraries.clone();
        let key = self.key;
        let again = move |label: &'static str| {
            let libraries = libraries.clone();
            outline_button("library-again", label, t).on_click(move |_, _, cx| {
                libraries.update(cx, |libraries, cx| libraries.start(key, true, cx));
            })
        };
        match stage {
            Stage::Idle => vec![
                heading("Name library functions", WHAT_IS_MATCHED, false, t),
                acts()
                    .child(primary_button("library-find", "Find library functions", false, t).on_click({
                        let libraries = self.libraries.clone();
                        move |_, _, cx| libraries.update(cx, |libraries, cx| libraries.start(key, true, cx))
                    }))
                    .into_any_element(),
            ],
            Stage::Reading { done, total } => {
                let detail = match total {
                    0 if !cfg!(windows) => "Looking for static libraries on this computer.".to_owned(),
                    0 => "Looking for Visual Studio and the Windows SDK on this computer.".to_owned(),
                    total => format!(
                        "{done} of {total} .lib files from Visual Studio and the Windows SDK on this computer. Nothing is downloaded."
                    ),
                };
                vec![heading("Reading library files…", &detail, true, t)]
            }
            Stage::Matching => {
                vec![heading("Matching library functions…", "Comparing this binary's functions with the library files' code.", true, t)]
            }
            Stage::NoToolchain => vec![
                heading("No library files on this computer", NONE_HERE, false, t),
                acts().child(again("Look again")).into_any_element(),
            ],
            Stage::NoMatches { checked, description } => vec![
                heading("No library functions matched", &format!("Checked {checked} functions. {description}"), false, t),
                acts().child(again("Match again")).into_any_element(),
            ],
            Stage::Failed(message) => vec![
                heading("Library functions couldn't be matched", message, false, t),
                acts().child(again("Try again")).into_any_element(),
            ],
            Stage::Proposal(proposal) => self.render_proposal(proposal, false, t),
            Stage::Naming(proposal) => self.render_proposal(proposal, true, t),
            Stage::Named(named) => self.render_named(named, t),
        }
    }

    fn render_proposal(&self, proposal: &Proposal, naming: bool, t: &Tokens) -> Vec<AnyElement> {
        let key = self.key;
        let mut out = vec![heading(&model::title(proposal.rows.len()), &proposal.description, false, t)];
        out.push(
            h_flex()
                .gap(px(14.))
                .pt(px(2.))
                .pb(px(6.))
                .child(count(proposal.count(Confidence::High), Confidence::High, t))
                .child(count(proposal.count(Confidence::Medium), Confidence::Medium, t))
                .child(count(proposal.count(Confidence::Low), Confidence::Low, t))
                .into_any_element(),
        );
        out.push(table_head(t).into_any_element());
        for ix in proposal.shown() {
            let row = &proposal.rows[ix];
            let address = row.address;
            let libraries = self.libraries.clone();
            let session = self.session.clone();
            let check = div()
                .id(("library-check", ix))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(16.))
                .rounded(px(4.))
                .when(row.checked, |check| check.bg(t.blue).child(Icon::new(IconName::Check).size(px(10.27)).text_color(white())))
                .when(!row.checked, |check| check.border_1().border_color(t.veil(0x40)))
                .when(!row.nameable(), |check| check.opacity(0.4))
                .when(row.nameable() && !naming, |check| {
                    check.cursor_pointer().on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        libraries.update(cx, |libraries, cx| libraries.toggle(key, address, cx));
                    })
                })
                .role(accesskit::Role::CheckBox)
                .aria_label(SharedString::from(format!("Name {} {}", row.now, row.becomes)))
                .aria_toggled(if row.checked { accesskit::Toggled::True } else { accesskit::Toggled::False });
            out.push(
                h_flex()
                    .id(("library-row", ix))
                    .w_full()
                    .h(px(26.))
                    .gap(px(8.))
                    .px(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|row| row.bg(t.veil(0x0a)))
                    .on_click(move |_, _, cx| {
                        let place = crate::binary::session::Place { function: Some(address), address: Some(address), name: None };
                        session.update(cx, |session, cx| session.navigate(key, place, cx));
                    })
                    .child(check)
                    .child(cell(118.).font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text_muted).child(row.now.clone()))
                    .child(
                        div()
                            .flex_none()
                            .size(px(12.))
                            .flex()
                            .items_center()
                            .child(Icon::new(IconName::MoveRight).size(px(12.)).text_color(t.text_faint)),
                    )
                    .child(
                        cell(158.)
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.syntax.function)
                            .child(row.becomes.clone()),
                    )
                    .child(cell(70.).text_size(px(11.5)).text_color(t.text_secondary).child(row.library.clone()))
                    .child(h_flex().flex_1().min_w_0().child(chip(row.confidence, t)))
                    .into_any_element(),
            );
        }
        let more = proposal.more();
        if more > 0 {
            let libraries = self.libraries.clone();
            out.push(
                h_flex()
                    .id("library-more")
                    .pt(px(2.))
                    .px(px(6.))
                    .pb(px(6.))
                    .cursor_pointer()
                    .role(accesskit::Role::Button)
                    .aria_label(SharedString::from(format!("{more} more")))
                    .on_click(move |_, _, cx| libraries.update(cx, |libraries, cx| libraries.expand(key, cx)))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .hover(|text| text.text_color(t.text_secondary))
                            .child(format!("{more} more")),
                    )
                    .into_any_element(),
            );
        }
        let checked = proposal.checked();
        let name: SharedString = if naming { "Naming…".into() } else { model::name_button(checked).into() };
        let libraries = self.libraries.clone();
        let cancel = self.libraries.clone();
        out.push(
            acts()
                .child(
                    primary_button("library-name", name, naming || checked == 0, t)
                        .on_click(move |_, _, cx| libraries.update(cx, |libraries, cx| libraries.name(key, cx))),
                )
                .when(!naming, |acts| {
                    acts.child(
                        outline_button("library-cancel", "Cancel", t)
                            .on_click(move |_, _, cx| cancel.update(cx, |libraries, cx| libraries.cancel(key, cx))),
                    )
                })
                .child(div().flex_1())
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child("You can undo this here"))
                .into_any_element(),
        );
        out
    }

    fn render_named(&self, named: &Named, t: &Tokens) -> Vec<AnyElement> {
        let key = self.key;
        let title = match named.count {
            1 => "1 function named".to_owned(),
            count => format!("{count} functions named"),
        };
        let mut out = vec![heading(&title, &named.description, false, t)];
        if let Some(error) = &named.error {
            out.push(div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.danger).child(error.clone()).into_any_element());
        }
        let undo = self.libraries.clone();
        let again = self.libraries.clone();
        out.push(
            acts()
                .pt(px(6.))
                .child(
                    primary_button("library-undo", if named.undoing { "Undoing…" } else { "Undo" }, named.undoing, t)
                        .on_click(move |_, _, cx| undo.update(cx, |libraries, cx| libraries.undo(key, cx))),
                )
                .child(
                    outline_button("library-again", "Match again", t)
                        .on_click(move |_, _, cx| again.update(cx, |libraries, cx| libraries.start(key, true, cx))),
                )
                .into_any_element(),
        );
        out
    }

    fn render_io(&self, io: &Io, t: &Tokens) -> Vec<AnyElement> {
        let key = self.key;
        let done = |id: &'static str, label: &'static str| {
            let libraries = self.libraries.clone();
            outline_button(id, label, t).on_click(move |_, _, cx| libraries.update(cx, |libraries, cx| libraries.dismiss_io(key, cx)))
        };
        match io {
            Io::Reading(file) => vec![heading(&format!("Reading {file}…"), "Imported scripts are read, never run.", true, t)],
            Io::Preview(preview) | Io::Bringing(preview) => {
                let bringing = matches!(io, Io::Bringing(_));
                let imported = &preview.imported;
                let mut out = vec![heading(&preview_title(preview), &preview_detail(preview), false, t)];
                out.push(
                    h_flex()
                        .gap(px(14.))
                        .pt(px(2.))
                        .pb(px(6.))
                        .child(dot_count(&format!("{} new", imported.created), t.green, t))
                        .when(imported.changed > 0, |row| row.child(dot_count(&format!("{} changed", imported.changed), t.yellow, t)))
                        .when(imported.skipped_total() > 0, |row| {
                            row.child(dot_count(&format!("{} left out", imported.skipped_total()), t.text_muted, t))
                        })
                        .into_any_element(),
                );
                for (reason, count) in &imported.skipped {
                    out.push(
                        div()
                            .px(px(6.))
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("{count} {}", dove_binary::wire::interop::skip_reason(reason)))
                            .into_any_element(),
                    );
                }
                let libraries = self.libraries.clone();
                let label: SharedString = if bringing { "Bringing in…".into() } else { bring_label(imported.writing()).into() };
                out.push(
                    acts()
                        .pt(px(6.))
                        .child(
                            primary_button("library-bring", label, bringing, t)
                                .on_click(move |_, _, cx| libraries.update(cx, |libraries, cx| libraries.bring_in(key, cx))),
                        )
                        .when(!bringing, |acts| acts.child(done("library-io-cancel", "Cancel")))
                        .into_any_element(),
                );
                out
            }
            Io::Done { title, detail } => {
                vec![heading(title, detail, false, t), acts().child(done("library-io-done", "Done")).into_any_element()]
            }
            Io::Failed { title, detail } => {
                vec![heading(title, detail, false, t), acts().child(done("library-io-done", "Done")).into_any_element()]
            }
        }
    }

    fn render_bring_names(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let import = |id: &'static str, title: &'static str, detail: &'static str| {
            let this = this.clone();
            io_row(id, IconName::FileInput, title, detail, t).on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.pick_import(window, cx));
            })
        };
        let export = |id: &'static str, title: &'static str, detail: &'static str, format: Option<ExportFormat>| {
            let this = this.clone();
            io_row(id, IconName::FileOutput, title, detail, t).on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.pick_export(format, window, cx));
            })
        };
        let debug = {
            let this = this.clone();
            io_row("io-from-debug-info", IconName::FingerprintPattern, "From debug info", "a PDB or DWARF file", t).on_click(
                move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.pick_debug_info(window, cx));
                },
            )
        };
        v_flex()
            .flex_none()
            .w(px(270.))
            .h_full()
            .gap(px(4.))
            .px(px(12.))
            .py(px(16.))
            .border_l_1()
            .border_color(t.veil(0x12))
            .child(section_title("Bring names in", t))
            .child(import("io-from-ida", "From IDA", ".idc, .map, or read an .i64"))
            .child(import("io-from-ghidra", "From Ghidra", "an exported XML file"))
            .child(import("io-from-a-list", "From a list", "symbols or CSV"))
            .child(debug)
            .child(div().h(px(12.)))
            .child(section_title("Send names out", t))
            .child(export("io-for-ida", "For IDA", "an IDAPython script", Some(ExportFormat::IdaPython)))
            .child(export("io-for-ghidra", "For Ghidra", "a Ghidra script", Some(ExportFormat::GhidraScript)))
            .child(export("io-as-a-list", "As a list", "MAP, CSV or Dove's own JSON", None))
            .child(div().h(px(8.)))
            .child(
                div()
                    .w_full()
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(t.text_faint)
                    .child("Imported scripts are read, never run."),
            )
    }
}

/// Pick a debug info file for binary `key` and load it; the outcome shows
/// as a notice.
pub(super) fn load_debug_info_for(libraries: &Entity<Libraries>, key: BinaryKey, window: &mut Window, cx: &mut App) {
    let paths = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Load".into()) });
    let libraries = libraries.clone();
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let loading = libraries.update(cx, |libraries, cx| libraries.load_debug_info(key, path, cx));
            let said = loading.await;
            let _ = cx.update(|window, cx| match said {
                Ok(text) => notify(window, cx, NoticeLevel::Info, text),
                Err(message) => notify(window, cx, NoticeLevel::Error, message),
            });
        })
        .detach();
}

/// The list format of a file name: `.map`, `.csv`, `.json` (Dove's own),
/// else an nm-style list.
fn list_format(path: &std::path::Path) -> ExportFormat {
    ExportFormat::of_list_extension(&path.extension().map(|extension| extension.to_string_lossy().into_owned()).unwrap_or_default())
}

fn names(count: usize) -> String {
    match count {
        1 => "1 name".to_owned(),
        count => format!("{count} names"),
    }
}

fn bring_label(count: usize) -> String {
    match count {
        1 => "Bring in 1 name".to_owned(),
        count => format!("Bring in {count} names"),
    }
}

fn preview_title(preview: &Preview) -> String {
    format!("{} from {}", names(preview.imported.writing()), preview.file)
}

/// What kind of file it was, how its addresses moved, and that nothing is
/// written yet.
fn preview_detail(preview: &Preview) -> String {
    let kind = match preview.imported.format.or(preview.format) {
        Some(ImportFormat::Idc) => "An IDA script, read and not run.",
        Some(ImportFormat::Map) => "A map file.",
        Some(ImportFormat::GhidraXml) => "A Ghidra XML export.",
        Some(ImportFormat::Symbols) => "A symbol list.",
        Some(ImportFormat::Csv) => "A CSV list.",
        None => "A names file.",
    };
    let moved = preview
        .imported
        .moved_by
        .as_ref()
        .map(|delta| format!(" Its addresses were moved by {delta} to this binary's."))
        .unwrap_or_default();
    format!("{kind}{moved} Nothing is written until you bring them in; names already here stay.")
}

fn heading(title: &str, detail: &str, busy: bool, t: &Tokens) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(3.))
        .child(
            h_flex()
                .gap(px(8.))
                .when(busy, |row| row.child(kit::spinner(13., t.text_muted)))
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title.to_owned())),
        )
        .child(div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.text_muted).child(detail.to_owned()))
        .into_any_element()
}

fn confidence_color(confidence: Confidence, t: &Tokens) -> Hsla {
    match confidence {
        Confidence::High => t.green,
        Confidence::Medium => t.yellow,
        Confidence::Low => t.text_muted,
    }
}

fn dot_count(label: &str, color: Hsla, t: &Tokens) -> Div {
    h_flex()
        .gap(px(5.))
        .child(div().flex_none().size(px(7.)).rounded_full().bg(color))
        .child(div().text_size(px(12.)).text_color(t.text_secondary).child(label.to_owned()))
}

fn count(count: usize, confidence: Confidence, t: &Tokens) -> Div {
    dot_count(&model::count_label(count, confidence), confidence_color(confidence, t), t)
}

/// A fixed-width cell of a row: one line, cut with an ellipsis.
fn cell(width: f32) -> Div {
    div().flex_none().w(px(width)).overflow_hidden().text_ellipsis().whitespace_nowrap()
}

fn table_head(t: &Tokens) -> Div {
    let head = |width: Option<f32>, text: &'static str| {
        let cell = match width {
            Some(width) => cell(width),
            None => div().flex_1().min_w_0(),
        };
        cell.text_size(px(10.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint).child(text)
    };
    h_flex()
        .w_full()
        .h(px(20.))
        .gap(px(8.))
        .px(px(6.))
        .child(head(Some(16.), ""))
        .child(head(Some(118.), "NOW"))
        .child(head(Some(12.), ""))
        .child(head(Some(158.), "BECOMES"))
        .child(head(Some(70.), "LIBRARY"))
        .child(head(None, "CONFIDENCE"))
}

/// high / medium / low, a dot and the word on the colour's tint.
fn chip(confidence: Confidence, t: &Tokens) -> Div {
    let color = confidence_color(confidence, t);
    h_flex()
        .flex_none()
        .gap(px(5.))
        .pl(px(6.))
        .pr(px(7.))
        .py(px(1.))
        .rounded(px(8.))
        .bg(with_alpha(color, 0x24))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
        .child(div().text_size(px(11.)).line_height(px(13.)).font_weight(FontWeight::MEDIUM).text_color(color).child(confidence.as_str()))
}

fn acts() -> Div {
    h_flex().w_full().gap(px(8.))
}

/// The light button of the row ("Name 44 functions"): 3/9 padding, 6
/// radius, 12 semibold on the text colour.
fn primary_button(id: &'static str, label: impl Into<SharedString>, disabled: bool, t: &Tokens) -> Stateful<Div> {
    let label: SharedString = label.into();
    h_flex()
        .id(id)
        .flex_none()
        .px(px(9.))
        .py(px(3.))
        .rounded(px(6.))
        .bg(t.primary)
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.on_primary)
        .whitespace_nowrap()
        .role(accesskit::Role::Button)
        .aria_label(label.clone())
        .when(disabled, |button| button.opacity(0.4).aria_disabled(true))
        .when(!disabled, |button| button.cursor_pointer().hover(|button| button.bg(t.primary.opacity(0.88))))
        .child(label)
}

/// The hairline button ("Cancel"): 3/9 padding, 6 radius, 12 medium.
fn outline_button(id: &'static str, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    let label: SharedString = label.into();
    h_flex()
        .id(id)
        .flex_none()
        .px(px(9.))
        .py(px(3.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.veil(0x24))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.text)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(|button| button.bg(t.veil(0x0d)))
        .role(accesskit::Role::Button)
        .aria_label(label.clone())
        .child(label)
}

fn section_title(text: &'static str, t: &Tokens) -> Div {
    div().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_secondary).child(text)
}

/// One way in or out: its icon, what and from what.
fn io_row(id: &'static str, icon: IconName, title: &'static str, detail: &'static str, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .h(px(34.))
        .gap(px(9.))
        .px(px(10.))
        .rounded(px(7.))
        .cursor_pointer()
        .hover(|row| row.bg(t.veil(0x0d)))
        .role(accesskit::Role::Button)
        .aria_label(SharedString::from(format!("{title}, {detail}")))
        .child(
            div()
                .flex_none()
                .size(px(14.))
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(icon).size(px(14.)).text_color(t.text_secondary)),
        )
        .child(
            v_flex()
                .gap(px(1.))
                .child(div().text_size(px(12.5)).text_color(t.text).child(title))
                .child(div().text_size(px(11.)).text_color(t.text_muted).child(detail)),
        )
}

impl Focusable for LibrariesDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for LibrariesDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId::page(self.key, &page())
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::Library
    }

    fn title(&self, _: &App) -> SharedString {
        "Library functions".into()
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text("Library functions")]
    }

    /// The binary its names are for (C5's `notepad.exe`).
    fn chip(&self, cx: &App) -> (SharedString, SharedString) {
        let name = self.session.read(cx).get(self.key).map(|binary| binary.name.clone()).unwrap_or_default();
        (name, SharedString::default())
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(page())
    }

    fn shown(&self, cx: &App) -> Shown {
        let status = match self.libraries.read(cx).binary(self.key).map(|binary| &binary.stage) {
            Some(Stage::Proposal(proposal) | Stage::Naming(proposal)) => vec![matches_words(proposal.rows.len()).into()],
            Some(Stage::Named(named)) => vec![format!("{} named", named.count).into()],
            _ => Vec::new(),
        };
        Shown {
            binary: Some(self.key),
            kind: KIND.name,
            title: "Library functions".into(),
            mode: Some("Signatures"),
            status,
            ..Shown::default()
        }
    }

    fn bottomless(&self, _: &App) -> bool {
        true
    }
}

/// "46 matches".
fn matches_words(count: usize) -> String {
    match count {
        1 => "1 match".to_owned(),
        count => format!("{count} matches"),
    }
}

impl Render for LibrariesDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (stage, io) =
            self.libraries.read(cx).binary(self.key).map(|binary| (binary.stage.clone(), binary.io.clone())).unwrap_or_default();
        let matches = self.render_matches(&stage, io.as_ref(), &t);
        let bring = self.render_bring_names(&t, cx);
        h_flex()
            .id("binary-libraries-document")
            .track_focus(&self.focus_handle)
            .size_full()
            .items_start()
            .bg(t.panel_bg)
            .child(matches)
            .child(bring)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dove_binary::wire::interop::{ImportStatus, Imported};
    use std::prelude::rust_2024::test;
    use std::sync::Arc;

    #[test]
    fn a_preview_says_what_comes_in() {
        let imported = Imported {
            status: ImportStatus::DryRun,
            format: Some(ImportFormat::Map),
            revision: 3,
            created: 12,
            changed: 0,
            unchanged: 4,
            skipped: vec![("generated".into(), 40)],
            moved_by: Some("-0x1000".into()),
            reason: None,
            message: String::new(),
        };
        let preview = Preview { file: "switch.map".into(), text: Arc::new(String::new()), format: Some(ImportFormat::Map), imported };
        assert_eq!(preview_title(&preview), "12 names from switch.map");
        assert_eq!(
            preview_detail(&preview),
            "A map file. Its addresses were moved by -0x1000 to this binary's. Nothing is written until you bring them in; names already here stay."
        );
        assert_eq!(bring_label(1), "Bring in 1 name");
        assert_eq!(matches_words(46), "46 matches");
        assert_eq!(list_format(std::path::Path::new("C:/out/switch.CSV")), ExportFormat::Csv);
        assert_eq!(list_format(std::path::Path::new("switch.syms")), ExportFormat::Symbols);
    }
}
