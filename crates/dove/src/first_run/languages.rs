//! The optional Languages page on macOS. The installer PTY belongs to
//! welcome, not to a project, and never goes into its saved layout.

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
        "typescript" => Package { name: "TypeScript", winget: "", brew: "typescript", apt: "", dnf: "", pacman: "", zypper: "" },
        "zig" => Package { name: "Zig", winget: "", brew: "zig", apt: "", dnf: "", pacman: "", zypper: "" },
        _ => toolchains::language_package(id).expect("a welcome language has a package"),
    }
}

struct Row {
    name: &'static str,
    found: bool,
    install: Option<Install>,
}

fn language_rows(
    compilers: &[(&str, Option<SharedString>)],
    typescript: bool,
    zig: bool,
    mut plan: impl FnMut(Package) -> Option<Install>,
) -> Vec<Row> {
    LANGUAGES
        .into_iter()
        .map(|(id, name)| {
            let found = match id {
                "typescript" => typescript,
                "zig" => zig,
                _ => compilers.iter().any(|(language, compiler)| *language == id && compiler.is_some()),
            };
            let install = if found { None } else { plan(package(id)).filter(|plan| plan.manager == PackageManager::Brew) };
            Row { name, found, install }
        })
        .collect()
}

fn install_error(rows: &[Row], name: &str, code: i32) -> Option<String> {
    if code != 0 {
        Some(format!("Homebrew exited with status {code}."))
    } else if rows.iter().any(|row| row.name == name && !row.found) {
        Some(format!("{name} wasn't found after the install. Check your PATH and toolchain setup."))
    } else {
        None
    }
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
        page.reload(None, cx);
        page
    }

    fn reload(&mut self, completed: Option<(&'static str, i32)>, cx: &mut Context<Self>) {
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
                language_rows(&compilers, typescript, zig, |package| {
                    let mut plan = open::install_command(&package, false)?;
                    // The terminal starts in the user's home, not Dove's current directory.
                    if plan.program.is_relative() {
                        plan.program = std::path::absolute(&plan.program).ok()?;
                    }
                    Some(plan)
                })
            })
            .await
        });
        cx.spawn(async move |this, cx| {
            let rows = scan.await;
            let _ = this.update(cx, |this, cx| {
                if let Some((name, code)) = completed {
                    this.error = install_error(&rows, name, code);
                }
                this.rows = Some(rows);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn running(&self, cx: &App) -> bool {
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
        let Some(program) = install.program.to_str().map(str::to_owned) else {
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
                        this.reload(Some((name, code)), cx);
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
            .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child("Languages"))
            .when(running, |content| {
                content
                    .child(div().text_size(px(13.)).text_color(t.text_secondary).child("Wait for Homebrew to finish before leaving setup."))
            });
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
        assert_eq!(LANGUAGES.map(|(id, _)| package(id).brew), ["llvm", "go", "rust", "python", "typescript", "zig"]);
        let typescript = package("typescript");
        assert_eq!([typescript.winget, typescript.apt, typescript.dnf, typescript.pacman, typescript.zypper], [""; 5]);
    }

    #[test]
    fn only_missing_languages_with_a_homebrew_plan_can_be_installed() {
        let compilers = [("go", Some("Go 1.26".into())), ("python", None)];
        let rows = language_rows(&compilers, true, false, |package| {
            assert!(!matches!(package.name, "Go" | "TypeScript"));
            let manager = match package.name {
                "Zig" => return None,
                "LLVM" => PackageManager::Apt,
                _ => PackageManager::Brew,
            };
            Some(Install { manager, program: "/opt/homebrew/bin/brew".into(), args: vec!["install".into(), package.brew.into()] })
        });
        let row = |name| rows.iter().find(|row| row.name == name).unwrap();
        assert!(row("Go").found && row("Go").install.is_none());
        assert!(row("TypeScript").found && row("TypeScript").install.is_none());
        assert!(!row("Zig").found && row("Zig").install.is_none());
        assert!(!row("C / C++").found && row("C / C++").install.is_none());
        assert!(!row("Python").found);
        assert_eq!(row("Python").install.as_ref().unwrap().args, ["install", "python"]);
    }

    #[test]
    fn install_succeeds_only_when_homebrew_exits_cleanly_and_the_tool_is_found() {
        let rows = language_rows(&[], true, false, |_| None);
        assert_eq!(install_error(&rows, "TypeScript", 0), None);
        assert_eq!(install_error(&rows, "TypeScript", 2).as_deref(), Some("Homebrew exited with status 2."));
        assert_eq!(install_error(&rows, "Zig", 2).as_deref(), Some("Homebrew exited with status 2."));
        assert!(install_error(&rows, "Zig", 0).unwrap().starts_with("Zig wasn't found after the install."));
    }
}
