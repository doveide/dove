//! Settings › Editor › Languages: every language dove has a server for,
//! with the server found (its version and where), whether it runs, and
//! Install, Update and Remove for the ones in dove's own folder. A language
//! whose compiler is missing (C / C++, Rust, Go, Python), or whose server
//! needs a runtime dove doesn't install, offers to install it with the
//! package manager (winget, Homebrew, apt...) in a terminal window (the old
//! first run's language installs); without one a server's runtime links to
//! its site. Each language can be switched
//! off, or given a program and arguments of the user's. Node.js, which the
//! npm-installed servers run on, has its own row. The rows sit in the
//! Languages card, styled as the page's rows.
//!
//! The list looks everything up again ([`installs::survey`]) when it opens
//! and when an install, update or removal ends; whether a server runs comes
//! live from the language servers.

use std::path::PathBuf;

use dove_lsp::locate::Origin;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    lsp::{
        self, ServerStatus,
        installs::{self, Installs, InstallsEvent, Job, LanguageRow, NODE, NodeRow},
    },
    panes::{file_icon, home_relative},
    theme::{Tokens, tokens},
    toolchains,
};
use dove_os::open::{Package, PackageManager};

const ROW_HEIGHT: f32 = 58.;
const ICON: f32 = 16.;
const NAME_WIDTH: f32 = 168.;
const NAME_SIZE: f32 = 13.;
const SWITCH_WIDTH: f32 = 32.;
const SWITCH_HEIGHT: f32 = 18.;
const KNOB: f32 = 14.;

/// The language servers' rows of Settings › Editor › Languages.
pub struct LanguageServersPage {
    rows: Option<Vec<LanguageRow>>,
    node: Option<NodeRow>,
    scan: Option<Task<()>>,
    /// The language whose own program and arguments are being edited.
    editing: Option<String>,
    path_field: Entity<InputState>,
    args_field: Entity<InputState>,
    installs: Entity<Installs>,
    /// This machine's package manager (winget, Homebrew, apt...), when it
    /// has one: compilers and runtimes install with it.
    installer: Option<PackageManager>,
    /// Each language with a compiler package and its compiler as found
    /// ([`toolchains::compilers`]).
    compilers: Vec<(&'static str, Option<SharedString>)>,
    /// The package installing in its terminal, and the last that failed.
    package: Option<(Package, Task<()>)>,
    package_failed: Option<Package>,
    _subscriptions: Vec<Subscription>,
}

impl LanguageServersPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let installs = installs::installs(cx);
        let lsp_store = lsp::store(cx);
        let path_field = cx.new(|cx| InputState::new(window, cx).placeholder("Found by dove"));
        let args_field = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.observe(&installs, |_, _, cx| cx.notify()),
            cx.subscribe(&installs, |this, _, event: &InstallsEvent, cx| match event {
                InstallsEvent::Finished => this.reload(cx),
            }),
            cx.observe(&lsp_store, |_, _, cx| cx.notify()),
            cx.subscribe(&path_field, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.save_custom(cx);
                }
            }),
            cx.subscribe(&args_field, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.save_custom(cx);
                }
            }),
        ];
        Self {
            rows: None,
            node: None,
            scan: None,
            editing: None,
            path_field,
            args_field,
            installs,
            installer: None,
            compilers: Vec::new(),
            package: None,
            package_failed: None,
            _subscriptions: subscriptions,
        }
    }

    /// Look every server up again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let work = cx.background_executor().spawn(async {
            (installs::survey(), dove_os::open::package_manager().map(|(manager, _)| manager), toolchains::compilers().await)
        });
        self.scan = Some(cx.spawn(async move |this, cx| {
            let ((rows, node), installer, compilers) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.rows = Some(rows);
                this.node = Some(node);
                this.installer = installer;
                this.compilers = compilers;
                this.scan = None;
                cx.notify();
            });
        }));
    }

    /// Install `package` with the package manager in a terminal window,
    /// then look everything up again.
    fn install_package(&mut self, package: Package, cx: &mut Context<Self>) {
        if self.installer.is_none() || self.package.is_some() {
            return;
        }
        let title = format!("Installing {}", package.name);
        let run = cx.background_executor().spawn(async move {
            let install = dove_os::open::install_command(&package, false).ok_or_else(|| "no package manager has it".to_owned())?;
            dove_os::open::run_in_terminal(&title, &install.program, &install.args).map_err(|error| error.to_string())
        });
        let task = cx.spawn(async move |this, cx| {
            let result = run.await;
            let _ = this.update(cx, |this, cx| {
                this.package = None;
                this.package_failed = match result {
                    Ok(true) => None,
                    Ok(false) => Some(package),
                    Err(error) => {
                        log::warn!("installing {}: {error}", package.name);
                        Some(package)
                    }
                };
                this.reload(cx);
                cx.notify();
            });
        });
        self.package = Some((package, task));
        self.package_failed = None;
        cx.notify();
    }

    /// Switch `language`'s server on or off.
    fn set_enabled(&mut self, language: &str, enabled: bool, cx: &mut Context<Self>) {
        self.update_settings(language, cx, |settings| settings.enabled = enabled);
    }

    fn update_settings(
        &mut self,
        language: &str,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut crate::settings::LanguageServerSettings),
    ) {
        let mut servers = crate::settings::language_servers();
        let entry = servers.entry(language.to_owned()).or_default();
        change(entry);
        let updated = entry.clone();
        if updated.is_default() {
            servers.remove(language);
        }
        let value = (!servers.is_empty()).then(|| serde_json::to_value(&servers).ok()).flatten();
        crate::settings::store::set(crate::pages::settings::editor::LANGUAGE_SERVERS_ID, &crate::settings::store::Scope::User, value, cx);
        if let Some(row) = self.rows.iter_mut().flatten().find(|row| row.language.id == language) {
            row.settings = updated;
        }
        let language = language.to_owned();
        lsp::store(cx).update(cx, |store, cx| store.refresh(Some(&language), None, cx));
        self.reload(cx);
        cx.notify();
    }

    /// Open (or close) `language`'s own program and arguments.
    fn edit_custom(&mut self, language: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.as_deref() == Some(language) {
            self.editing = None;
            cx.notify();
            return;
        }
        let Some(row) = self.rows.iter().flatten().find(|row| row.language.id == language) else {
            return;
        };
        let path = row.settings.path.as_ref().map(|path| path.display().to_string()).unwrap_or_default();
        let args = row.settings.args.as_ref().map(|args| args.join(" ")).unwrap_or_default();
        // Empty arguments mean the registry's.
        let args = if args.is_empty() {
            dove_lsp::registry::registry().servers_of(row.language).next().map(|server| server.args.join(" ")).unwrap_or_default()
        } else {
            args
        };
        self.path_field.update(cx, |field, cx| field.set_value(path, window, cx));
        self.args_field.update(cx, |field, cx| field.set_value(args, window, cx));
        self.editing = Some(language.to_owned());
        self.path_field.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Save the program and arguments being edited; empty fields go back
    /// to what dove finds.
    fn save_custom(&mut self, cx: &mut Context<Self>) {
        let Some(language) = self.editing.take() else {
            return;
        };
        let path = self.path_field.read(cx).value().trim().to_owned();
        let args = self.args_field.read(cx).value().trim().to_owned();
        if !path.is_empty() {
            self.clear_failed_install(&language, cx);
        }
        self.update_settings(&language, cx, |settings| {
            settings.path = (!path.is_empty()).then(|| PathBuf::from(path.trim_matches('"')));
            settings.args = (!args.is_empty()).then(|| args.split_whitespace().map(str::to_owned).collect());
        });
    }

    /// Clear a stale managed-install failure for `language` when the user
    /// supplies their own server program.
    fn clear_failed_install(&self, language: &str, cx: &mut Context<Self>) {
        let Some(lang) = dove_lsp::registry::registry().language(language) else {
            return;
        };
        let folders: Vec<&str> = dove_lsp::registry::registry().servers_of(lang).map(installs::folder).collect();
        self.installs.update(cx, |installs, cx| {
            for folder in folders {
                if matches!(installs.job(folder), Some(Job::Failed { .. })) {
                    installs.clear(folder, cx);
                }
            }
        });
    }

    /// The install job relevant to `row`: a running job always shows, while a
    /// stale failed managed-install attempt is ignored once a custom or system
    /// server is found or the language server is already running.
    fn active_job<'a>(&self, row: &LanguageRow, installs: &'a Installs, cx: &App) -> Option<&'a Job> {
        let folder = row.offer.as_ref().map(|(server, _)| installs::folder(server)).or_else(|| {
            row.found
                .as_ref()
                .filter(|(_, found, _)| matches!(found.origin, Origin::Managed { .. }))
                .map(|(server, _, _)| installs::folder(server))
        });
        let job = folder.and_then(|folder| installs.job(folder))?;
        let found_origin = row.found.as_ref().map(|(_, found, _)| &found.origin);
        let running = matches!(lsp::language_status(&row.language.id, cx), Some(ServerStatus::Running));
        let kind = match job {
            Job::Running { .. } => JobKind::Running,
            Job::Failed { .. } => JobKind::Failed,
        };
        install_job_applies(found_origin, running, kind).then_some(job)
    }

    /// The row's status pill: what its server is doing.
    fn status(&self, row: &LanguageRow, cx: &App) -> (&'static str, Tone) {
        let installs = self.installs.read(cx);
        if let Some(job) = self.active_job(row, installs, cx) {
            return match job {
                Job::Running { verb: "Removing", .. } => ("removing", Tone::Busy),
                Job::Running { verb: "Updating", .. } => ("updating", Tone::Busy),
                Job::Running { .. } => ("installing", Tone::Busy),
                Job::Failed { .. } => ("failed", Tone::Bad),
            };
        }
        if !row.settings.enabled {
            return ("off", Tone::Quiet);
        }
        match lsp::language_status(&row.language.id, cx) {
            Some(ServerStatus::Running) => ("running", Tone::Good),
            Some(ServerStatus::Failed(_)) => ("failed", Tone::Bad),
            Some(ServerStatus::Starting | ServerStatus::Detecting | ServerStatus::Restarting) if row.found.is_some() => {
                ("starting", Tone::Busy)
            }
            _ if row.found.is_some() => ("installed", Tone::Fine),
            _ => ("missing", Tone::Quiet),
        }
    }

    fn render_row(&self, row: &LanguageRow, last: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let id = row.language.id.as_str();
        let (status, tone) = self.status(row, cx);
        let sample = row.language.files.first().map_or_else(|| "file".to_owned(), |glob| glob.replace('*', "file"));
        let (server_line, location) = match &row.found {
            Some((server, found, version)) => {
                let name = match version {
                    Some(version) => format!("{} {version}", server.id),
                    None => server.id.clone(),
                };
                let place = match &found.origin {
                    Origin::Managed { .. } => "in dove's folder".to_owned(),
                    Origin::Custom => format!("your program, {}", home_relative(&found.program)),
                    Origin::System => found.program.parent().map(|dir| home_relative(dir).to_string()).unwrap_or_default(),
                };
                (name, place)
            }
            None => match &row.offer {
                Some((server, Ok(plan))) => (
                    server.id.clone(),
                    if plan.installs_node() {
                        "not installed · needs Node.js, installed with it".to_owned()
                    } else if plan.emulated() {
                        format!("not installed · {}", dove_lsp::install::EMULATED)
                    } else {
                        "not installed".to_owned()
                    },
                ),
                Some((server, Err(blocked))) => (server.id.clone(), format!("not installed · {blocked}")),
                None => (String::new(), "not installed".to_owned()),
            },
        };
        // The language's compiler as found, or that it is missing.
        let location = match self.compilers.iter().find(|(language, _)| *language == id) {
            Some((_, Some(compiler))) => format!("{location} · {compiler}"),
            Some((_, None)) => match toolchains::language_package(id) {
                Some(package) => format!("{location} · {} not installed", package.name),
                None => location,
            },
            None => location,
        };
        let installs = self.installs.read(cx);
        let job = self.active_job(row, installs, cx);
        let (job, progress) = match job {
            Some(Job::Running { progress, .. }) => (Some(JobKind::Running), Some(progress.message.clone())),
            Some(Job::Failed { reason, .. }) => (Some(JobKind::Failed), Some(reason.lines().next().unwrap_or_default().to_owned())),
            None => (None, None),
        };
        let enabled = row.settings.enabled;
        let customized = row.settings.path.is_some() || row.settings.args.is_some();
        let editing = self.editing.as_deref() == Some(id);

        let actions = self.render_actions(row, job, t, cx);
        let language = id.to_owned();
        let switch = switch(("language-server-switch", row_index(row)), enabled, t)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_enabled(&language, !enabled, cx)));
        let language = id.to_owned();
        let more = h_flex()
            .id(("language-server-custom", row_index(row)))
            .flex_none()
            .size(px(24.))
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(editing || customized, |button| button.bg(t.accent_tint))
            .hover(|style| style.bg(t.hover_bg))
            .child(Icon::new(IconName::SlidersHorizontal).size(px(13.)).text_color(if customized { t.accent } else { t.text_muted }))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.edit_custom(&language, window, cx)));

        v_flex()
            .w_full()
            .when(!last, |column| column.border_b_1().border_color(t.border_subtle))
            .child(
                h_flex()
                    .w_full()
                    .min_h(px(ROW_HEIGHT))
                    .gap(px(12.))
                    .px(px(14.))
                    .child(file_icon(&PathBuf::from(sample), t.text_secondary, t).flex_none().size(px(ICON)))
                    .child(
                        div()
                            .flex_none()
                            .w(px(NAME_WIDTH))
                            .text_size(px(NAME_SIZE))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(if enabled { t.text } else { t.text_muted })
                            .child(row.language.name.clone()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().truncate().text_size(t.ui_size).text_color(t.text_secondary).child(server_line))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(t.status_size)
                                    .text_color(if job == Some(JobKind::Failed) { t.danger } else { t.text_muted })
                                    .child(progress.unwrap_or(location)),
                            ),
                    )
                    .child(status_pill(SharedString::new_static(status), tone.color(t)).flex_none())
                    .children(actions)
                    .child(more)
                    .child(switch),
            )
            .when(editing, |column| column.child(self.render_custom(t, cx)))
            .into_any_element()
    }

    /// Install, Update, Remove, Cancel or Retry, as the row stands.
    fn render_actions(&self, row: &LanguageRow, job: Option<JobKind>, t: &Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let index = row_index(row);
        let mut actions = Vec::new();
        match job {
            Some(JobKind::Running) => {
                let folder = row
                    .offer
                    .as_ref()
                    .map(|(server, _)| installs::folder(server).to_owned())
                    .or_else(|| row.found.as_ref().map(|(server, _, _)| installs::folder(server).to_owned()))
                    .unwrap_or_default();
                actions.push(
                    row_button(("language-server-cancel", index), "Cancel", t)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.installs.update(cx, |installs, cx| installs.cancel(&folder, cx))
                        }))
                        .into_any_element(),
                );
                return actions;
            }
            Some(JobKind::Failed) => {
                if let Some((server, Ok(_))) = &row.offer {
                    let server = *server;
                    actions.push(
                        row_button(("language-server-retry", index), "Retry", t)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.installs.update(cx, |installs, cx| installs.install(server, cx))
                            }))
                            .into_any_element(),
                    );
                }
            }
            None => {}
        }
        match &row.found {
            Some((server, found, _)) if matches!(found.origin, Origin::Managed { .. }) => {
                let server = *server;
                if let Some(version) = &row.update {
                    actions.push(
                        accent_button(("language-server-update", index), format!("Update to {version}"), true, t)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.installs.update(cx, |installs, cx| installs.install(server, cx))
                            }))
                            .into_any_element(),
                    );
                }
                actions.push(
                    row_button(("language-server-remove", index), "Remove", t)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.installs.update(cx, |installs, cx| installs.remove(server, cx))
                        }))
                        .into_any_element(),
                );
            }
            Some(_) => {}
            None => {
                if let Some((server, Ok(_))) = &row.offer
                    && job.is_none()
                {
                    let server = *server;
                    actions.push(
                        accent_button(("language-server-install", index), "Install", true, t)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.installs.update(cx, |installs, cx| installs.install(server, cx))
                            }))
                            .into_any_element(),
                    );
                }
            }
        }
        let needs = match (&row.found, &row.offer) {
            (None, Some((_, Err(dove_lsp::install::Blocked::Needs(toolchain))))) => Some(*toolchain),
            _ => None,
        };
        let id = row.language.id.as_str();
        let compiler_missing = self.compilers.iter().any(|(language, found)| *language == id && found.is_none());
        let compiler = if compiler_missing { toolchains::language_package(id) } else { None };
        let package = compiler.or_else(|| needs.map(toolchains::runtime_package));
        if let Some(package) = package {
            let installing = self.package.as_ref().map(|(running, _)| *running);
            if installing == Some(package) {
                actions.push(
                    accent_button(("language-package-installing", index), format!("Installing {}…", package.name), false, t)
                        .into_any_element(),
                );
            } else if let Some(manager) = self.installer.filter(|manager| manager.id(&package).is_some())
                && self.package_failed != Some(package)
            {
                actions.push(
                    accent_button(("language-package-install", index), format!("Install {}", package.name), installing.is_none(), t)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.install_package(package, cx)))
                        .managed_tooltip(move |window, cx| {
                            Tooltip::new(format!("Installs {} with {} in a terminal window", package.name, manager.name()))
                                .build(window, cx)
                        })
                        .into_any_element(),
                );
            } else if let Some(toolchain) = needs {
                let url = toolchain.url();
                actions.push(
                    row_button(("language-server-get", index), format!("Get {}", toolchain.name()), t)
                        .on_click(move |_, _, cx| cx.open_url(url))
                        .into_any_element(),
                );
            }
        }
        actions
    }

    /// The program and arguments fields under a row.
    fn render_custom(&self, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let field = |label: &'static str, input: &Entity<InputState>| {
            h_flex().gap(px(10.)).child(div().flex_none().w(px(76.)).text_size(t.row_size).text_color(t.text_muted).child(label)).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(7.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.border_strong)
                    .font_family(t.mono_font.clone())
                    .child(Input::new(input).appearance(false).px_0().py_0().text_size(px(12.))),
            )
        };
        v_flex()
            .w_full()
            .gap(px(8.))
            .pl(px(14. + ICON + 12.))
            .pr(px(14.))
            .pb(px(12.))
            .child(field("Program", &self.path_field))
            .child(field("Arguments", &self.args_field))
            .child(
                h_flex()
                    .gap(px(8.))
                    .justify_end()
                    .child(div().flex_1().text_size(t.status_size).text_color(t.text_muted).child("Empty fields use what dove finds."))
                    .child(row_button("language-server-custom-cancel", "Cancel", t).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.editing = None;
                        cx.notify();
                    })))
                    .child(
                        accent_button("language-server-custom-save", "Save", true, t)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save_custom(cx))),
                    ),
            )
    }

    /// Node.js: dove's own, one on PATH, or missing.
    fn render_node(&self, node: &NodeRow, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let job = self.installs.read(cx).job(NODE);
        let (line, place, status, tone) = match (&node.found, job) {
            (_, Some(Job::Running { progress, verb, .. })) => {
                ("Node.js".to_owned(), progress.message.clone(), if *verb == "Removing" { "removing" } else { "installing" }, Tone::Busy)
            }
            (_, Some(Job::Failed { reason, .. })) => {
                ("Node.js".to_owned(), reason.lines().next().unwrap_or_default().to_owned(), "failed", Tone::Bad)
            }
            (Some(found), None) => {
                let name = node.version.as_ref().map_or_else(|| "Node.js".to_owned(), |version| format!("Node.js {version}"));
                let place = match found.origin {
                    Origin::Managed { .. } => "in dove's folder".to_owned(),
                    _ => found.program.parent().map(|dir| home_relative(dir).to_string()).unwrap_or_default(),
                };
                (name, place, "installed", Tone::Fine)
            }
            (None, None) => {
                ("Node.js".to_owned(), "not installed · installed with the first server that needs it".to_owned(), "missing", Tone::Quiet)
            }
        };
        let mut actions: Vec<AnyElement> = Vec::new();
        match (&node.found, job) {
            (_, Some(Job::Running { .. })) => actions.push(
                row_button("node-cancel", "Cancel", t)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.installs.update(cx, |installs, cx| installs.cancel(NODE, cx))))
                    .into_any_element(),
            ),
            (Some(found), _) if matches!(found.origin, Origin::Managed { .. }) => actions.push(
                row_button("node-remove", "Remove", t)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.installs.update(cx, |installs, cx| installs.remove_node(cx))))
                    .into_any_element(),
            ),
            (None, _) if node.installable => actions.push(
                accent_button("node-install", "Install", true, t)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.installs.update(cx, |installs, cx| installs.install_node(cx))))
                    .into_any_element(),
            ),
            _ => {}
        }
        h_flex()
            .w_full()
            .min_h(px(ROW_HEIGHT))
            .gap(px(12.))
            .px(px(14.))
            .child(file_icon(&PathBuf::from("package.json"), t.text_secondary, t).flex_none().size(px(ICON)))
            .child(
                div()
                    .flex_none()
                    .w(px(NAME_WIDTH))
                    .text_size(px(NAME_SIZE))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(t.text)
                    .child("Node.js runtime"),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().truncate().text_size(t.ui_size).text_color(t.text_secondary).child(line))
                    .child(div().truncate().text_size(t.status_size).text_color(t.text_muted).child(place)),
            )
            .child(status_pill(SharedString::new_static(status), tone.color(t)).flex_none())
            .children(actions)
            .into_any_element()
    }
}

/// How a status pill reads.
#[derive(Clone, Copy)]
enum Tone {
    Good,
    Fine,
    Busy,
    Bad,
    Quiet,
}

impl Tone {
    fn color(self, t: &Tokens) -> Hsla {
        match self {
            Tone::Good => t.status_done,
            Tone::Fine => t.text_secondary,
            Tone::Busy => t.warning,
            Tone::Bad => t.danger,
            Tone::Quiet => t.text_muted,
        }
    }
}

/// A stable number for the row's element ids.
fn row_index(row: &LanguageRow) -> usize {
    dove_lsp::registry::registry().languages.iter().position(|language| language.id == row.language.id).unwrap_or_default()
}

/// A small on/off switch; the caller adds the click.
fn switch(id: impl Into<ElementId>, on: bool, t: &Tokens) -> Stateful<Div> {
    let travel = SWITCH_WIDTH - KNOB - 4.;
    div()
        .id(id)
        .relative()
        .flex_none()
        .w(px(SWITCH_WIDTH))
        .h(px(SWITCH_HEIGHT))
        .rounded(px(SWITCH_HEIGHT / 2.))
        .cursor_pointer()
        .bg(if on { t.blue } else { t.border_strong })
        .child(div().absolute().top(px(2.)).left(px(2. + if on { travel } else { 0. })).size(px(KNOB)).rounded_full().bg(t.toggle_knob))
}

/// Whether an install job should override a language row's status and message.
/// A failed managed-install attempt no longer applies once a custom or system
/// server is configured/found or the language server is already running.
fn install_job_applies(found_origin: Option<&Origin>, server_running: bool, job: JobKind) -> bool {
    match job {
        JobKind::Running => true,
        JobKind::Failed => !server_running && !matches!(found_origin, Some(Origin::Custom | Origin::System)),
    }
}

/// What a row's install, update or removal is doing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum JobKind {
    Running,
    Failed,
}

impl Render for LanguageServersPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (Some(rows), Some(node)) = (self.rows.clone(), self.node.clone()) else {
            // Opened: look everything up (once; an answer fills the rows).
            if self.scan.is_none() {
                self.reload(cx);
            }
            return div()
                .flex()
                .items_center()
                .w_full()
                .h(px(ROW_HEIGHT))
                .px(px(14.))
                .text_size(px(13.))
                .text_color(t.text_muted)
                .child("Looking for language servers…");
        };
        // Every language ruled off, then Node.js; the card rules off the
        // row after it.
        let languages: Vec<AnyElement> = rows.iter().map(|row| self.render_row(row, false, &t, cx)).collect();
        div().flex().flex_col().w_full().children(languages).child(self.render_node(&node, &t, cx))
    }
}

/// A dot and a word on a faint tile of `color`: "found", "running".
fn status_pill(text: SharedString, color: Hsla) -> Div {
    h_flex()
        .min_w_0()
        .gap(px(5.))
        .px(px(8.))
        .py(px(1.))
        .rounded_full()
        .bg(color.opacity(0.133))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(color).child(text))
}

/// A row's outline button (Cancel, Remove, Get …), as the page's others;
/// callers add the click.
fn row_button(id: impl Into<ElementId>, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .px(px(9.))
        .py(px(3.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(|this| this.bg(t.surface_hover))
        .text_size(px(12.))
        .line_height(px(15.))
        .text_color(t.text)
        .child(label.into())
}

/// A row's main button (Install, Update, Save), as the page's primary
/// ones; dimmed and inert unless `enabled`. Callers add the click.
fn accent_button(id: impl Into<ElementId>, label: impl Into<SharedString>, enabled: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .px(px(10.))
        .py(px(3.))
        .rounded(px(6.))
        .bg(t.text)
        .text_size(px(12.))
        .line_height(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.chrome_bg)
        .child(label.into())
        .map(|button| if enabled { button.cursor_pointer().hover(|this| this.opacity(0.9)) } else { button.opacity(0.45) })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use dove_lsp::locate::Origin;

    use super::{JobKind, install_job_applies};

    #[test]
    fn a_working_custom_or_system_server_hides_an_earlier_install_failure() {
        assert!(install_job_applies(None, false, JobKind::Failed));
        assert!(!install_job_applies(Some(&Origin::Custom), false, JobKind::Failed));
        assert!(!install_job_applies(Some(&Origin::Custom), true, JobKind::Failed));
        assert!(!install_job_applies(Some(&Origin::System), false, JobKind::Failed));
        assert!(!install_job_applies(Some(&Origin::Managed { version: "1.0".into() }), true, JobKind::Failed));
        assert!(install_job_applies(Some(&Origin::Custom), true, JobKind::Running));
    }
}
