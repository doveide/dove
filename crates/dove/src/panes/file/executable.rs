//! A file pane over a program or library (A1, "a program opened from
//! Files"): instead of "isn't a text file", a page says what the file is
//! (its kind, format, machine and size), what its headers say ("Read from
//! the file") and what Dove can do with it, and opens it in the Binary view
//! (Ctrl Alt B), puts it in the agents' composer (Ask AI about it) or
//! compares it with another build. No button runs it.

mod facts;

use dove_binary::wire::units::size_label;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub(super) use facts::FactsState;

use super::FilePanel;
use crate::{
    actions::OpenFileInBinary,
    binary::{
        CompareWith, OpenInBinary,
        summary::{Kind, Summary},
    },
    kit::Control as _,
    panes::agents_panel::CodeRef,
    theme::Tokens,
};

impl FilePanel {
    /// Read the file's first bytes off the UI thread: an executable gets
    /// its page, and the engine reads its headers for the facts.
    pub(super) fn probe_executable(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let read = cx.background_executor().spawn(async move { crate::binary::summary::read(&path).ok().flatten() });
        cx.spawn(async move |this, cx| {
            let summary = read.await;
            let _ = this.update(cx, |this, cx| {
                // Still the file that isn't text (not shown as hex since).
                if this.binary.is_some() && this.executable != summary {
                    this.executable = summary;
                    this.executable_facts = FactsState::Idle;
                    if this.executable.is_some() {
                        this.read_facts(cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Ask the engine for what the headers say (sections, imports,
    /// exports, debug info, the SHA-256).
    fn read_facts(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let root = self.deps.project.read(cx).root().to_path_buf();
        self.executable_facts = FactsState::Reading;
        let read = cx.background_executor().spawn(async move { facts::read(&path, &root).await });
        cx.spawn(async move |this, cx| {
            let facts = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.executable_facts == FactsState::Reading {
                    this.executable_facts = match facts {
                        Ok(facts) => FactsState::Ready(facts),
                        Err(message) => FactsState::Failed(message),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Open the file in the Binary view (the page's button, Ctrl Alt B).
    pub(super) fn open_in_binary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.executable.is_some() {
            window.dispatch_action(Box::new(OpenInBinary { path: self.path.clone() }), cx);
        }
    }

    /// Compare with…: pick the other build, then the Binary view compares
    /// the two.
    fn compare_with(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Compare with".into()),
        });
        let path = self.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(other) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |_, window, cx| window.dispatch_action(Box::new(CompareWith { path, other }), cx));
        })
        .detach();
    }

    /// The status bar's words for an executable, in the caret's place:
    /// "notepad.exe", "PE · x64", "360 KB", "Program".
    pub(crate) fn executable_status_words(&self) -> Option<Vec<SharedString>> {
        let summary = self.executable.as_ref()?;
        let mut format = summary.format.label().to_owned();
        if let Some(architecture) = summary.architecture {
            format = format!("{format} · {architecture}");
        }
        let mut words = vec![self.name.clone(), format.into(), size_label(summary.size).into()];
        words.extend(kind_word(summary.kind).map(SharedString::new_static));
        Some(words)
    }

    /// The page for an executable (summary 222292).
    pub(super) fn render_executable(&self, summary: &Summary, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let keys = crate::palette::keys_for(&OpenFileInBinary, cx);
        let path = self.path.clone();
        let mut subtitle = vec![summary.description().to_owned(), summary.format.label().to_owned()];
        subtitle.extend(summary.architecture.map(str::to_owned));
        subtitle.push(size_label(summary.size));
        div()
            .id("file-executable")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(18.))
            // 36px under the breadcrumb, less the 2px the pane's body
            // already leaves.
            .pt(px(34.))
            .px(px(64.))
            .pb(px(24.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(44.))
                            .rounded(px(10.))
                            .bg(t.veil(0x0d))
                            .child(Icon::new(IconName::Binary).size(px(22.)).text_color(t.text_secondary)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .line_height(px(24.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .truncate()
                                    .child(self.name.clone()),
                            )
                            .child(
                                div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text_muted).child(subtitle.join(" \u{b7} ")),
                            ),
                    ),
            )
            .child(div().w(px(600.)).max_w_full().text_size(px(13.)).line_height(px(20.)).text_color(t.text_secondary).child(
                "This file is machine code, so it can't be shown as text. Open it in Binary to read it as C and assembly, \
                 with every line tied to the bytes it came from. Nothing in the file runs.",
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        card_button("file-open-in-binary", IconName::Binary, 14., "Open in Binary", keys, true, t)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_in_binary(window, cx))),
                    )
                    .child(card_button("file-ask-ai", IconName::Sparkles, 12., "Ask AI about it", None, false, t).on_click(
                        move |_, window, cx| {
                            let code = CodeRef { path: path.clone(), lines: None, text: None };
                            crate::panes::agents_panel::add_context(code, window, cx);
                        },
                    ))
                    .child(
                        card_button("file-compare-with", IconName::ArrowLeftRight, 14., "Compare with\u{2026}", None, false, t)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.compare_with(window, cx))),
                    ),
            )
            .child(
                div().w_full().flex().items_start().gap(px(16.)).pt(px(6.)).child(self.render_facts(summary, t)).child(
                    card(t)
                        .flex_1()
                        .min_w_0()
                        .gap(px(8.))
                        .child(card_head(IconName::Sparkles, 12., "What Dove can do with it", t))
                        .child(div().w_full().text_size(px(12.)).line_height(px(19.)).text_color(t.text_secondary).child(
                            "Decompile every function to C \u{b7} Find strings, bytes and constants \u{b7} Follow callers and \
                                 callees \u{b7} Rename and comment as you learn \u{b7} Compare two versions \u{b7} Run one function \
                                 in a safe emulator",
                        ))
                        .child(
                            div()
                                .w_full()
                                .pt(px(6.))
                                .text_size(px(11.5))
                                .line_height(px(17.))
                                .text_color(t.text_muted)
                                .child("Also opens ELF, Mach-O, APK, IPA, IPSW, .NET, Java, WebAssembly, firmware and console discs."),
                        ),
                ),
            )
            .into_any_element()
    }

    /// "Read from the file": the headers' facts.
    fn render_facts(&self, summary: &Summary, t: &Tokens) -> Div {
        // (label, value, in the code font)
        let mut rows: Vec<(&'static str, Option<String>, bool)> = Vec::new();
        if let Some(entry) = summary.entry {
            rows.push(("Entry point", Some(dove_binary::wire::hex(entry)), true));
        }
        if let Some(base) = summary.image_base {
            rows.push(("Image base", Some(dove_binary::wire::hex(base)), true));
        }
        let failed = match &self.executable_facts {
            FactsState::Ready(facts) => {
                let facts = facts.clone();
                rows.extend(
                    [
                        ("Sections", facts.sections, true),
                        ("Imports", facts.imports, false),
                        ("Exports", facts.exports, false),
                        ("Debug info", facts.debug, false),
                        ("SHA-256", facts.sha256, true),
                    ]
                    .into_iter()
                    .filter(|(_, value, _)| value.is_some()),
                );
                None
            }
            FactsState::Idle | FactsState::Reading => {
                // Their rows while the engine reads the headers.
                rows.extend(["Sections", "Imports", "Exports", "Debug info", "SHA-256"].map(|label| (label, None, false)));
                None
            }
            FactsState::Failed(message) => Some(message.clone()),
        };
        card(t)
            .w(px(380.))
            .flex_none()
            .gap(px(4.))
            .child(card_head(IconName::FileSearch, 14., "Read from the file", t))
            .children(rows.into_iter().map(|(label, value, mono)| {
                div()
                    .w_full()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .text_size(px(12.))
                    .child(div().w(px(110.)).flex_none().line_height(px(15.)).text_color(t.text_muted).child(label))
                    .child(match value {
                        Some(value) => div()
                            .min_w_0()
                            .truncate()
                            .text_color(t.text)
                            .when(mono, |this| this.font_family(t.mono_font.clone()).line_height(px(16.)))
                            .when(!mono, |this| this.line_height(px(15.)))
                            .child(value),
                        None => div().line_height(px(15.)).text_color(t.text_faint).child("Reading\u{2026}"),
                    })
            }))
            .when_some(failed, |this, message| {
                this.child(
                    div()
                        .w_full()
                        .pt(px(4.))
                        .text_size(px(11.5))
                        .line_height(px(17.))
                        .text_color(t.text_muted)
                        .child(format!("Dove could not read the rest of the headers: {message}")),
                )
            })
    }
}

/// The status bar's last word: what kind of file it is.
fn kind_word(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::WindowsProgram | Kind::Program => Some("Program"),
        Kind::WindowsLibrary | Kind::Library => Some("Library"),
        Kind::WindowsDriver => Some("Driver"),
        Kind::EfiProgram => Some("UEFI program"),
        Kind::Object => Some("Object file"),
        Kind::KernelExtension => Some("Kernel extension"),
        Kind::Other => None,
    }
}

/// One of the page's two cards: a faint fill and hairline, 10px corners.
fn card(t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .items_start()
        .pt(px(12.))
        .px(px(14.))
        .pb(px(14.))
        .rounded(px(10.))
        .bg(t.veil(0x08))
        .border_1()
        .border_color(t.veil(0x14))
}

/// A card's heading: its icon and title.
fn card_head(icon: IconName, size: f32, title: &'static str, t: &Tokens) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(7.))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(14.))
                .child(Icon::new(icon).size(px(size)).text_color(t.text_muted)),
        )
        .child(div().text_size(px(12.5)).line_height(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
}

/// The page's buttons (222299): 12.5px on 6px / 12px padding, 7px corners;
/// the primary one a light fill with its keys in faint mono, the others a
/// hairline.
fn card_button(
    id: &'static str,
    icon: IconName,
    icon_size: f32,
    label: &'static str,
    keys: Option<SharedString>,
    primary: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let (bg, hover, text, weight) = if primary {
        (t.primary, t.primary.opacity(0.88), t.on_primary, FontWeight::SEMIBOLD)
    } else {
        (t.veil(0x00), t.veil(0x0d), t.text, FontWeight::MEDIUM)
    };
    let icon_color = if primary { t.on_primary } else { t.text_secondary };
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .py(px(6.))
        .px(px(12.))
        .rounded(px(7.))
        .bg(bg)
        .when(!primary, |this| this.border_1().border_color(t.veil(0x24)))
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .control(accesskit::Role::Button, label, t)
        .when_some(keys.clone(), |this, keys| this.aria_keyshortcuts(keys))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(14.))
                .child(Icon::new(icon).size(px(icon_size)).text_color(icon_color)),
        )
        .child(div().text_size(px(12.5)).line_height(px(15.)).font_weight(weight).text_color(text).whitespace_nowrap().child(label))
        .when_some(keys, |this, keys| {
            this.child(
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.5))
                    .line_height(px(14.))
                    .text_color(t.text_faint)
                    .whitespace_nowrap()
                    .child(keys),
            )
        })
}
