//! The optional Languages page on macOS. The installer PTY belongs to
//! welcome, not to a project, and never goes into its saved layout.

use dove_lsp::registry::Toolchain;
use dove_os::open::{self, Install, Package, PackageManager};
use dove_terminal::{TerminalEvent, TerminalView};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{projects::ui, theme::tokens, toolchains};

const LANGUAGES: [(&str, &str); 6] =
    [("c", "C / C++"), ("go", "Go"), ("rust", "Rust"), ("python", "Python"), ("typescript", "TypeScript"), ("zig", "Zig")];

fn package(id: &str) -> Package {
    match id {
        "typescript" => Package { name: "TypeScript", brew: "node typescript", ..toolchains::runtime_package(Toolchain::Node) },
        "zig" => Package { name: "Zig", winget: "", brew: "zig", apt: "", dnf: "", pacman: "", zypper: "" },
        _ => toolchains::language_package(id).expect("a welcome language has a package"),
    }
}

struct Row {
    name: &'static str,
    found: bool,
    install: Option<Install>,
}

struct Installer {
    name: &'static str,
    view: Entity<TerminalView>,
    _exit: Subscription,
}

pub(super) struct Languages {
    rows: Option<Vec<Row>>,
    installer: Option<Installer>,
    error: Option<String>,
}

impl Languages {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let mut page = Self { rows: None, installer: None, error: None };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.rows = None;
        let scan = cx.background_executor().spawn(async {
            let extras = smol::unblock(|| {
                let typescript = toolchains::probe_program("tsc", &["--version"]).is_some();
                let zig = toolchains::probe_program("zig", &["version"]).is_some();
                (typescript, zig)
            });
            let compilers = toolchains::compilers().await;
            let (typescript, zig) = extras.await;
            smol::unblock(move || {
                LANGUAGES
                    .into_iter()
                    .map(|(id, name)| {
                        let found = match id {
                            "typescript" => typescript,
                            "zig" => zig,
                            _ => compilers.iter().any(|(language, compiler)| *language == id && compiler.is_some()),
                        };
                        let install = if found {
                            None
                        } else {
                            open::install_command(&package(id), false).filter(|plan| plan.manager == PackageManager::Brew)
                        };
                        Row { name, found, install }
                    })
                    .collect::<Vec<_>>()
            })
            .await
        });
        cx.spawn(async move |this, cx| {
            let rows = scan.await;
            let _ = this.update(cx, |this, cx| {
                if this.error.is_none()
                    && let Some(installer) = &this.installer
                    && rows.iter().any(|row| row.name == installer.name && !row.found)
                {
                    this.error = Some(format!("{} wasn't found after the install.", installer.name));
                }
                this.rows = Some(rows);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn running(&self, cx: &App) -> bool {
        self.installer.as_ref().is_some_and(|installer| installer.view.read(cx).exit_status().is_none())
    }

    fn install(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.running(cx) {
            return;
        }
        let Some(row) = self.rows.as_ref().and_then(|rows| rows.get(ix)) else {
            return;
        };
        let Some(install) = &row.install else { return };
        let name = row.name;
        self.error = None;
        let program = std::path::absolute(&install.program).ok().and_then(|path| path.into_os_string().into_string().ok());
        let Some(program) = program else {
            self.error = Some("Dove couldn't resolve the path to Homebrew.".into());
            cx.notify();
            return;
        };
        match TerminalView::spawn_program(program, install.args.clone(), dove_home::home_dir(), tokens(cx).terminal_style(), cx) {
            Ok(view) => {
                let exit = cx.subscribe(&view, |this, view, event: &TerminalEvent, cx| {
                    if matches!(event, TerminalEvent::Exited)
                        && let Some(code) = view.read(cx).exit_status()
                    {
                        if code != 0 {
                            this.error = Some(format!("Homebrew exited with status {code}."));
                        }
                        this.reload(cx);
                    }
                });
                view.focus_handle(cx).focus(window, cx);
                self.installer = Some(Installer { name, view, _exit: exit });
            }
            Err(err) => self.error = Some(format!("Couldn't open the installer terminal: {err}")),
        }
        cx.notify();
    }
}

impl Render for Languages {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let running = self.running(cx);
        let mut content = v_flex()
            .size_full()
            .min_h_0()
            .gap(px(12.))
            .p(px(24.))
            .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child("Languages"));
        if let Some(rows) = &self.rows {
            content = content.child(h_flex().flex_wrap().gap(px(8.)).children(rows.iter().enumerate().map(|(ix, row)| {
                if !running && row.install.is_some() {
                    ui::outline_btn(row.name, format!("Install {}", row.name), None, &t)
                        .on_click(cx.listener(move |this, _, window, cx| this.install(ix, window, cx)))
                        .into_any_element()
                } else {
                    div()
                        .text_size(px(13.))
                        .text_color(t.text_secondary)
                        .child(if row.found { format!("{} ✓", row.name) } else { row.name.into() })
                        .into_any_element()
                }
            })));
            if rows.iter().any(|row| !row.found) && rows.iter().all(|row| row.install.is_none()) {
                content = content.child(
                    div().text_size(px(13.)).text_color(t.text_secondary).child("Install Homebrew to enable one-click language installs."),
                );
            }
        } else {
            content = content.child(div().text_size(px(13.)).text_color(t.text_secondary).child("Looking for compilers and tools…"));
        }
        content
            .when_some(self.error.clone(), |content, error| content.child(div().text_size(px(13.)).text_color(t.red).child(error)))
            .when_some(self.installer.as_ref(), |content, installer| {
                content.child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(t.veil(0x14))
                        .overflow_hidden()
                        .child(
                            div()
                                .flex_none()
                                .bg(t.raised_bg)
                                .px(px(12.))
                                .py(px(6.))
                                .text_size(px(13.))
                                .child(format!("Homebrew · {}", installer.name)),
                        )
                        .child(div().flex_1().min_h_0().child(installer.view.clone())),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn homebrew_formulas_install_the_tools_welcome_checks_for() {
        assert_eq!(LANGUAGES.map(|(id, _)| package(id).brew), ["llvm", "go", "rust", "python@3.13", "node typescript", "zig"]);
    }
}
