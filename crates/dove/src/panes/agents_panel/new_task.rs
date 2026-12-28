//! The new-task box: the chat box under the tasks list ("Describe a new
//! task, or ask AI"; "Ask AI, or describe a task" under the first chat),
//! and the one at the bottom of the Agents tab. Sending starts a task on
//! the box's Ask / Always allow and model ([`tasks::start`]) and reports it
//! ([`NewTaskEvent::Started`]).

use std::{path::PathBuf, sync::Arc};

use gpui_kit::*;

use super::{
    CodeRef,
    model_menu::chat_picker,
    symbol_picker::{SymbolPicker, SymbolPickerEvent},
    task_view::{add_code, context_items},
};
use crate::{
    agents::AgentSession,
    kit::{Menu, MenuEvent, MenuItem, menu_overlay},
    panes::agent::composer::{Composer, ComposerDeps, ComposerEvent, TaskLook},
    project::Project,
    tasks::{self, Permission},
};

/// The box's words under the tasks list and on the board (5001, 39321).
const PLACEHOLDER: &str = "Describe a new task, or ask AI";
/// Under the first chat's greeting (145946), as in a task's own box.
const FIRST_CHAT_PLACEHOLDER: &str = "Ask AI, or describe a task";

#[derive(Clone, Debug)]
pub enum NewTaskEvent {
    /// A task started from the box.
    Started(Entity<AgentSession>),
    /// The box's `/resume [text]`, as [`super::TaskViewEvent::Resume`].
    Resume(Option<String>),
    ResumePick,
}

pub struct NewTask {
    /// The project of the box's window: the flow it names, the first chat
    /// it greets in (a window behind another names its own).
    project: Entity<Project>,
    composer: Entity<Composer>,
    permission: Permission,
    /// Picked in the box; `None` runs the configured model.
    model: Option<Arc<str>>,
    effort: Option<Arc<str>>,
    /// Picked in the box's "+" › Flow; `None` runs the project's flow.
    flow: Option<dove_agents::FlowChoice>,
    /// Shows the flow as a chip in the box's bar (the Agents tab's box).
    flow_chip: bool,
    /// Start the next task in its own git worktree branch (matching Ctrl+K's
    /// "on new branch" option).
    new_branch: bool,
    menu: Option<(Entity<Menu>, Subscription)>,
    symbol_picker: Option<(Entity<SymbolPicker>, Subscription)>,
    /// What a follow-up or branched task carries from the task it came
    /// from (its brief and a summary), put before the typed prompt when
    /// the task starts.
    carried: Option<String>,
    /// The words the box shows now.
    placeholder: &'static str,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NewTaskEvent> for NewTask {}

impl Focusable for NewTask {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.focus_handle(cx)
    }
}

impl NewTask {
    pub fn new(project: Entity<Project>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        tasks::init(cx);
        let cwd = project.read(cx).root().to_path_buf();
        let composer = cx.new(|cx| Composer::for_task(ComposerDeps { cwd, agent_name: "AI".into() }, PLACEHOLDER, window, cx));
        let mut subscriptions = vec![cx.subscribe_in(&composer, window, Self::on_composer_event)];
        if let Some(library) = crate::flow_triggers::FlowLibrary::global(cx) {
            subscriptions.push(cx.observe(&library, |this, _, cx| this.sync(cx)));
        }
        let mut this = Self {
            project,
            composer,
            permission: tasks::default_permission(cx),
            model: None,
            effort: None,
            flow: None,
            flow_chip: false,
            new_branch: false,
            menu: None,
            symbol_picker: None,
            carried: None,
            placeholder: PLACEHOLDER,
            _subscriptions: subscriptions,
        };
        this.sync(cx);
        this
    }

    /// Put `text` in the box and focus it (an idea, "Start a follow-up
    /// task").
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_string();
        self.composer.update(cx, |composer, cx| composer.set_text(text, window, cx));
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(cx);
        self.composer.update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// Put `code` in the box.
    pub fn add_context(&mut self, code: Vec<CodeRef>, window: &mut Window, cx: &mut Context<Self>) {
        add_code(&self.composer, code, window, cx);
    }

    /// Attach `paths` (dropped files) to the box and focus it.
    pub fn attach_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| composer.attach_paths(paths, window, cx));
    }

    /// Control whether the inner composer card handles file drops itself.
    pub fn set_own_drop_target(&mut self, own: bool, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| composer.set_own_drop_target(own, cx));
    }

    /// Carry `context` into the next task started from the box (the Agents
    /// tab's "Start a follow-up task" / "Branch into a new task"); `None`
    /// drops it.
    pub fn carry(&mut self, context: Option<String>, cx: &mut Context<Self>) {
        self.carried = context;
        cx.notify();
    }

    /// Show the flow the next task runs as a chip in the box's bar, with
    /// its picker (the Agents tab's box, 39321); it follows the library.
    pub fn show_flow_chip(&mut self, cx: &mut Context<Self>) {
        self.flow_chip = true;
        self.sync(cx);
    }

    /// The flow chip's menu: pick a flow for this task, switch the default
    /// flow (for this project or all projects), or open Edit flows.
    fn open_flow_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let pick: super::flow_pick::OnPick = std::rc::Rc::new(move |flow, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.flow = flow;
                this.sync(cx);
            });
        });
        let this_reset = cx.weak_entity();
        let on_default_changed: crate::pages::flows::default_team::OnChanged = std::rc::Rc::new(move |_, cx| {
            let _ = this_reset.update(cx, |this, cx| {
                this.flow = None;
                this.sync(cx);
            });
        });
        let root = (!self.project.read(cx).is_none()).then(|| self.project_dir(cx));
        let picked_id = self.flow.as_ref().and_then(super::flow_pick::id_of);
        let project = super::flow_pick::flow_name(None, &self.project_dir(cx), cx);
        let mut items = super::flow_pick::flow_items(picked_id.as_deref(), None, Some(project), pick, cx);
        items.extend(super::flow_pick::default_team_items(picked_id.as_deref(), root, Some(on_default_changed), cx));
        let anchor = self.composer.read(cx).flow_anchor();
        let menu = cx.new(|cx| {
            Menu::new(items, point(anchor.left(), anchor.top() - px(4.)), Anchor::BottomLeft, window, cx)
                .width(crate::pages::flows::default_team::MENU_W)
        });
        let subscription = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, _, cx| {
            if let MenuEvent::Dismissed = event {
                this.menu = None;
                cx.notify();
            }
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    /// "+ Context › Symbols…": the picker over the box.
    fn open_symbol_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = self.composer.read(cx).add_anchor();
        let picker = cx.new(|cx| SymbolPicker::new(anchor, window, cx));
        let subscription = cx.subscribe_in(&picker, window, |this, _, event: &SymbolPickerEvent, window, cx| {
            if let SymbolPickerEvent::Picked(quote) = event {
                this.add_quote(quote.clone(), window, cx);
            }
            this.symbol_picker = None;
            this.composer.update(cx, |composer, cx| composer.focus(window, cx));
            cx.notify();
        });
        self.symbol_picker = Some((picker, subscription));
        cx.notify();
    }

    /// Put `quote` (a terminal's output, the problems, a symbol) in the box.
    pub fn add_quote(&mut self, quote: crate::panes::agent::code_context::Quote, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            composer.attach_lines(quote, window, cx);
            composer.focus(window, cx);
        });
    }

    /// What a task started from the box starts with.
    pub fn options(&self, _: &App) -> tasks::StartOptions {
        tasks::StartOptions { permission: self.permission, model: self.model.clone() }
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let selected_model = self.model.clone().or_else(|| tasks::default_model(cx));
        let external_cli = selected_model.as_deref().and_then(dove_agents::acp::parse_model_selector).is_some();
        let model = selected_model.map(|model| {
            let name = tasks::model_choices(cx).into_iter().find(|choice| choice.id == model).map_or_else(
                || SharedString::from(model.rsplit('/').next().unwrap_or(&model).to_string()),
                |choice| SharedString::from(super::model_menu::short_name(&choice.name).to_string()),
            );
            let logo = crate::chrome::provider_logo::logo(&model, model.split_once('/').map(|(provider, _)| provider));
            (name, logo)
        });
        let cwd = self.project_dir(cx);
        let is_off = super::flow_pick::is_flow_off(self.flow.as_ref(), &cwd, cx);
        let flow = self.flow_chip.then(|| super::flow_pick::flow_name(self.flow.as_ref(), &cwd, cx));
        let flow_off_pill = (!self.flow_chip && is_off).then(|| SharedString::from(super::flow_pick::NO_FLOW));
        let look = TaskLook {
            permission: self.permission,
            model,
            model_fixed: false,
            reply: None,
            flow,
            flow_off: self.flow_chip && is_off,
            flow_off_pill,
            external_cli,
            allow_btw: false,
            side_thread: false,
        };
        self.composer.update(cx, |composer, cx| composer.set_task_look(look, cx));
    }

    fn on_composer_event(&mut self, _: &Entity<Composer>, event: &ComposerEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ComposerEvent::Submit { text, attachments, .. } => {
                let options = self.options(cx);
                let effort = self.effort.clone();
                let flow = self.flow.clone();
                let prompt = match self.carried.take() {
                    Some(context) => format!("{context}\n\n{text}"),
                    None => text.clone(),
                };
                if self.new_branch {
                    let root = self.project_dir(cx);
                    let branch = crate::palette::branch_name(&prompt);
                    let attachments = attachments.clone();
                    let this = cx.weak_entity();
                    let made = cx.background_executor().spawn({
                        let root = root.clone();
                        async move {
                            use crate::shell::branches;
                            if !branches::has_commit(&root) {
                                return Ok(None);
                            }
                            let trees = branches::task_trees(&root);
                            let name = branches::unused_branch(&root, &branch, &trees);
                            branches::create_worktree(&root, &name, &trees).map(Some)
                        }
                    });
                    window
                        .spawn(cx, async move |cx| {
                            let made = made.await;
                            let _ = cx.update(|window, cx| {
                                let target = match made {
                                    Ok(Some(tree)) => {
                                        if let Some(left_out) = tree.left_out {
                                            crate::workspace::notify(
                                                window,
                                                cx,
                                                crate::project::NoticeLevel::Info,
                                                left_out.to_string(),
                                            );
                                        }
                                        tree.path
                                    }
                                    Ok(None) => {
                                        let said = "Nothing is committed here yet, so the task works in the project folder, not on a branch of its own";
                                        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, said);
                                        root
                                    }
                                    Err(err) => {
                                        let said = format!("Couldn't make a branch for the task, so it works on the current branch: {err}");
                                        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, said);
                                        root
                                    }
                                };
                                if let Some(session) = tasks::start_in_on_flow(target, prompt, attachments, options, flow, window, cx) {
                                    if effort.is_some() {
                                        session.update(cx, |session, cx| {
                                            session.command(dove_agents::Command::SetThinking { level: effort }, cx);
                                        });
                                    }
                                    let _ = this.update(cx, |_, cx| cx.emit(NewTaskEvent::Started(session)));
                                }
                            });
                        })
                        .detach();
                } else if let Some(session) = tasks::start_on_flow(prompt, attachments.clone(), options, flow, window, cx) {
                    if effort.is_some() {
                        session.update(cx, |session, cx| {
                            session.command(dove_agents::Command::SetThinking { level: effort }, cx);
                        });
                    }
                    cx.emit(NewTaskEvent::Started(session));
                }
            }
            ComposerEvent::PermissionPicked(permission) => {
                self.permission = *permission;
                self.sync(cx);
            }
            ComposerEvent::AddContext => {
                let this = cx.weak_entity();
                let symbols: std::rc::Rc<dyn Fn(&mut Window, &mut App)> = std::rc::Rc::new(move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.open_symbol_picker(window, cx));
                });
                let mut items = context_items(&self.composer, symbols, cx);
                let this = cx.weak_entity();
                let pick: super::flow_pick::OnPick = std::rc::Rc::new(move |flow, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.flow = flow;
                        this.sync(cx);
                    });
                });
                items.push(MenuItem::separator());
                let branch_this = cx.weak_entity();
                items.push(
                    MenuItem::new("Run on new branch")
                        .icon(gpui_kit::assets::IconName::GitBranch)
                        .checked(self.new_branch)
                        .detail(if self.new_branch { "own worktree" } else { "current branch" })
                        .on_select(move |_, cx| {
                            let _ = branch_this.update(cx, |this, cx| {
                                this.new_branch = !this.new_branch;
                                cx.notify();
                            });
                        }),
                );
                let this_reset = cx.weak_entity();
                let on_default_changed: crate::pages::flows::default_team::OnChanged = std::rc::Rc::new(move |_, cx| {
                    let _ = this_reset.update(cx, |this, cx| {
                        this.flow = None;
                        this.sync(cx);
                    });
                });
                let project = super::flow_pick::flow_name(None, &self.project_dir(cx), cx);
                items.push(super::flow_pick::flow_row(
                    self.flow.as_ref().and_then(super::flow_pick::id_of).as_deref(),
                    None,
                    Some(project),
                    pick,
                    Some(on_default_changed),
                    cx,
                ));
                let anchor = self.composer.read(cx).add_anchor();
                let menu =
                    cx.new(|cx| Menu::new(items, point(anchor.left() - px(87.), anchor.top() - px(8.)), Anchor::BottomLeft, window, cx));
                let subscription = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, _, cx| {
                    if let MenuEvent::Dismissed = event {
                        this.menu = None;
                        cx.notify();
                    }
                });
                self.menu = Some((menu, subscription));
                cx.notify();
            }
            ComposerEvent::ModelPicker => {
                let current = self.model.clone().or_else(|| tasks::default_model(cx));
                let anchor = self.composer.read(cx).model_anchor();
                let (this, effort_of) = (cx.weak_entity(), cx.weak_entity());
                let set_effort = move |level, _: &mut Window, cx: &mut App| {
                    let _ = effort_of.update(cx, |this, cx| {
                        this.effort = Some(level);
                        cx.notify();
                    });
                };
                chat_picker(format!("new-task-model-{}", cx.entity_id()), current, self.effort.clone(), anchor, set_effort).open(
                    window,
                    cx,
                    move |model, _, window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.model = Some(model);
                            this.sync(cx);
                            this.composer.update(cx, |composer, cx| composer.focus(window, cx));
                            cx.notify();
                        });
                    },
                );
            }
            ComposerEvent::ChangeDefaultPermission => window.dispatch_action(Box::new(crate::actions::OpenProvidersSettings), cx),
            ComposerEvent::Resume(query) => cx.emit(NewTaskEvent::Resume(query.clone())),
            ComposerEvent::ResumePick => cx.emit(NewTaskEvent::ResumePick),
            ComposerEvent::FlowPicker => self.open_flow_menu(window, cx),
            _ => {}
        }
    }
}

impl Render for NewTask {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The panel's box (not the board's, which shows the flow chip)
        // while the first chat greets.
        let greeting = !self.flow_chip && super::first_chat::shown_for(self.project.read(cx).root(), cx);
        let placeholder = if greeting { FIRST_CHAT_PLACEHOLDER } else { PLACEHOLDER };
        if placeholder != self.placeholder {
            self.placeholder = placeholder;
            self.composer.update(cx, |composer, cx| composer.set_placeholder(placeholder, window, cx));
        }
        div()
            .w_full()
            .child(self.composer.clone())
            .children(self.menu.as_ref().map(|(menu, _)| menu_overlay(menu, cx)))
            .children(self.symbol_picker.as_ref().map(|(picker, _)| deferred(picker.clone()).with_priority(2)))
    }
}

impl NewTask {
    /// The project's folder: whose flow a task started from the box runs
    /// when none is picked.
    pub(crate) fn project_dir(&self, cx: &App) -> std::path::PathBuf {
        self.project.read(cx).root().to_path_buf()
    }
}
