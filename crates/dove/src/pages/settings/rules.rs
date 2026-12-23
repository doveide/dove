//! Settings › Agents › Permission rules (frame "Dove IDE · Settings ·
//! Agents · Permission rules"), reached from Settings › Agents' "All
//! permission rules ›", a request's "See all permission rules" and the
//! rule toast's "See rules": what agents may do without asking, what
//! always asks and what is never allowed, for this project and all
//! projects, with what each rule let through; find, filter, add, edit and
//! remove them. Rules live in the files `dove_agent::permissions::rules`
//! reads before every call (the ones added here or with Always allow in
//! the user's own, also for one project; a project's committed ones in its
//! `.dove/permissions.json`), the kinds of action in Settings › Agents'
//! settings.

use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dove_agent::permissions::rules::{self, Effect, Rule, Target, Usage};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::{
    ai::ids,
    settings::store::{self, Scope},
    theme::{Tokens, tokens, with_alpha},
};

/// Whether the page shows in place of Settings › Agents, and its view.
#[derive(Default)]
struct Shown {
    open: bool,
    view: Option<Entity<RulesView>>,
    /// A rule to open for editing when the page opens ("Edit the rule").
    edit: Option<String>,
}

impl Global for Shown {}

/// Open the page (on `edit`'s rule, when given).
pub fn open(edit: Option<String>, window: &mut Window, cx: &mut App) {
    let shown = cx.default_global::<Shown>();
    shown.open = true;
    shown.edit = edit;
    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_settings_page(crate::settings::registry::Page::Agents, window, cx));
        cx.default_global::<Shown>().open = true;
        cx.refresh_windows();
    });
}

/// Whether the page is shown.
pub fn is_open(cx: &App) -> bool {
    cx.try_global::<Shown>().is_some_and(|shown| shown.open)
}

/// Open the page from Settings › Agents itself.
pub fn open_here(cx: &mut App) {
    cx.default_global::<Shown>().open = true;
    cx.refresh_windows();
}

/// Back to Settings › Agents.
pub fn close(cx: &mut App) {
    if cx.has_global::<Shown>() {
        cx.global_mut::<Shown>().open = false;
    }
    cx.refresh_windows();
}

/// The page, for the project at `root`.
pub fn render(root: Option<PathBuf>, window: &mut Window, cx: &mut App) -> AnyElement {
    let view = match cx.default_global::<Shown>().view.clone() {
        Some(view) => view,
        None => {
            let view = cx.new(|cx| RulesView::new(window, cx));
            cx.default_global::<Shown>().view = Some(view.clone());
            view
        }
    };
    let edit = cx.default_global::<Shown>().edit.take();
    view.update(cx, |view, cx| {
        view.root = root;
        if let Some(pattern) = edit {
            view.edit_pattern(&pattern, window, cx);
        }
    });
    view.into_any_element()
}

/// Which rules the page lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    Commands,
    Internet,
    Files,
    Git,
}

const FILTERS: [(Filter, &str); 5] =
    [(Filter::All, "All"), (Filter::Commands, "Commands"), (Filter::Internet, "Internet"), (Filter::Files, "Files"), (Filter::Git, "Git")];

/// The four groups, in the page's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Allowed,
    Asks,
    Never,
    BuiltIn,
}

/// Where a row comes from, which says how to remove or edit it.
#[derive(Clone, Debug, PartialEq)]
enum Source {
    /// A rule in this file.
    Rule(PathBuf, Rule),
    /// A pattern of Settings › Agents' allowed commands, in this scope.
    Listed(Scope, String),
    /// A kind of action's setting, in this scope.
    Policy(&'static str, Scope),
    /// Can't be changed.
    Fixed,
}

/// One row of the page.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    group: Group,
    icon: IconName,
    /// Patterns, shown as code; else `label` in plain words.
    code: Vec<String>,
    label: String,
    meta: Option<String>,
    /// Added in the last minutes: lit, its note in blue.
    fresh: bool,
    /// "dove" or "All projects"; none for a row of the defaults.
    scope: Option<String>,
    kind: Filter,
    source: Source,
}

impl Row {
    fn text(&self) -> String {
        format!("{} {} {}", self.code.join(" "), self.label, self.meta.as_deref().unwrap_or_default()).to_lowercase()
    }

    fn shown(&self, filter: Filter, query: &str) -> bool {
        let kind = filter == Filter::All || self.kind == filter || (filter == Filter::Commands && self.kind == Filter::Git);
        kind && (query.is_empty() || self.text().contains(&query.to_lowercase()))
    }
}

/// The add or edit form.
struct Form {
    /// The row being edited; `None`: a new rule.
    editing: Option<Source>,
    target: Target,
    effect: Effect,
    project: bool,
    input: Entity<TextareaState>,
    error: Option<String>,
}

pub struct RulesView {
    root: Option<PathBuf>,
    search: Entity<InputState>,
    query: String,
    filter: Filter,
    form: Option<Form>,
    /// "What agents ran this week" is open.
    ran: bool,
    hovered: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl RulesView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a rule"));
        let subscriptions = vec![
            cx.subscribe(&search, |this, input, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    this.query = input.read(cx).value().trim().to_owned();
                    cx.notify();
                }
            }),
            cx.observe_global::<store::Changed>(|_, cx| cx.notify()),
        ];
        Self {
            root: None,
            search,
            query: String::new(),
            filter: Filter::All,
            form: None,
            ran: false,
            hovered: None,
            _subscriptions: subscriptions,
        }
    }

    fn project_name(&self) -> Option<String> {
        self.root.as_ref().and_then(|root| root.file_name()).map(|name| name.to_string_lossy().into_owned())
    }

    /// Every row, from the rule files, the allowed commands and the kinds
    /// of action.
    fn rows(&self) -> Vec<Row> {
        let agent_dir = dove_agents::native::agent_dir();
        let usage = agent_dir.as_deref().map(rules::usage).unwrap_or_default();
        let project = self.project_name();
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        if let (Some(root), Some(name)) = (&self.root, &project) {
            files.push((rules::project_file(root), name.clone()));
        }
        if let Some(dir) = &agent_dir {
            files.push((rules::user_file(dir), "All projects".to_owned()));
        }
        let user_scope = |scope: &Scope| match scope {
            Scope::Project(_) => project.clone().unwrap_or_default(),
            Scope::User => "All projects".to_owned(),
        };
        let now = rules::now();
        let mut out = Vec::new();
        for (file, scope) in &files {
            if let Some(error) = rules::unreadable(file) {
                out.push(Row {
                    group: Group::Asks,
                    icon: IconName::TriangleAlert,
                    code: Vec::new(),
                    label: "Every action: these rules can't be read".to_owned(),
                    meta: Some(format!("{} ({error}). Fix it in an editor; dove won't change it until then.", file.display())),
                    fresh: false,
                    scope: Some(scope.clone()),
                    kind: Filter::All,
                    source: Source::Fixed,
                });
            }
            for rule in rules::load(file).iter() {
                // The user's own rules for another project aren't this one's.
                if !rule.applies_in(self.root.as_deref()) {
                    continue;
                }
                let scope = match (&rule.project, &project) {
                    (Some(_), Some(name)) => name,
                    _ => scope,
                };
                out.push(rule_row(file, rule, scope, &usage, now));
            }
        }
        let scopes: Vec<Scope> = self.root.iter().map(|root| Scope::Project(root.clone())).chain([Scope::User]).collect();
        for scope in &scopes {
            let listed: Vec<String> =
                store::own(ids::ALLOWED_COMMANDS, scope).and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default();
            for pattern in listed {
                let uses = usage.counts.get(&pattern).copied().unwrap_or(0);
                out.push(Row {
                    group: Group::Allowed,
                    icon: IconName::Terminal,
                    code: vec![pattern.clone()],
                    label: String::new(),
                    meta: Some(with_uses("added by you".to_owned(), uses)),
                    fresh: false,
                    scope: Some(user_scope(scope)),
                    kind: if pattern.starts_with("git ") { Filter::Git } else { Filter::Commands },
                    source: Source::Listed(scope.clone(), pattern),
                });
            }
        }
        // The kinds of action: each at the scope that sets it.
        let policy = |id: &'static str| -> (String, Scope) {
            for scope in &scopes {
                if let Some(value) = store::own(id, scope).and_then(|value| value.as_str().map(str::to_owned)) {
                    return (value, scope.clone());
                }
            }
            let default = store::value(id, None).as_str().unwrap_or("ask").to_owned();
            (default, Scope::User)
        };
        let deleted = format!("they go to {}", dove_os::trash::NAME);
        let kinds: [(&'static str, IconName, Filter, &str, &str, &str); 5] = [
            (
                ids::ALLOW_EDIT,
                IconName::Pencil,
                Filter::Files,
                "Edit files in this project",
                "changes still wait for you to Keep them",
                "Edit files in the project",
            ),
            (ids::ALLOW_RUN, IconName::Terminal, Filter::Commands, "Any command", "runs without asking", "Any other command"),
            (ids::ALLOW_DELETE, IconName::Trash, Filter::Files, "Delete files in this project", &deleted, "Delete files in the project"),
            (ids::ALLOW_INTERNET, IconName::Globe, Filter::Internet, "Any website", "looks things up without asking", "Any other website"),
            (
                ids::ALLOW_PUSH,
                IconName::ArrowUp,
                Filter::Git,
                "Push, publish or open a pull request",
                "sends changes without asking",
                "Push, publish or open a pull request",
            ),
        ];
        for (id, icon, kind, allowed, note, asks) in kinds {
            let (value, scope) = policy(id);
            let set_here = store::own(id, &scope).is_some();
            let (group, label, meta) = match value.as_str() {
                "allow" => (Group::Allowed, allowed.to_owned(), Some(note.to_owned())),
                "deny" => (Group::Never, allowed.replace(" in this project", ""), Some("told no without asking you".to_owned())),
                _ => (Group::Asks, asks.to_owned(), None),
            };
            let removable = group != Group::Asks && (set_here || value != "ask");
            out.push(Row {
                group,
                icon,
                code: Vec::new(),
                label,
                meta,
                fresh: false,
                scope: removable.then(|| user_scope(&scope)),
                kind,
                source: if removable { Source::Policy(id, scope) } else { Source::Fixed },
            });
        }
        let fixed = |group, icon, label: &str, meta: Option<&str>, scope: Option<&str>, kind| Row {
            group,
            icon,
            code: Vec::new(),
            label: label.to_owned(),
            meta: meta.map(str::to_owned),
            fresh: false,
            scope: scope.map(str::to_owned),
            kind,
            source: Source::Fixed,
        };
        out.push(fixed(
            Group::Allowed,
            IconName::GitBranch,
            "Read git: status, diff, log",
            Some("built in"),
            Some("All projects"),
            Filter::Git,
        ));
        out.push(fixed(Group::Asks, IconName::FolderOpen, "Edit or delete files outside the project", None, None, Filter::Files));
        out.push(fixed(
            Group::BuiltIn,
            IconName::Key,
            "Your API keys",
            Some("never shown to agents or put in their terminals"),
            None,
            Filter::All,
        ));
        out
    }

    /// Open the form on the rule with `pattern`.
    fn edit_pattern(&mut self, pattern: &str, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows();
        if let Some(row) = rows.into_iter().find(|row| row.code.iter().any(|code| code == pattern)) {
            self.open_form(Some(row), window, cx);
        }
    }

    fn open_form(&mut self, row: Option<Row>, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6).placeholder("cargo test *"));
        let (target, effect, project, text) = match row.as_ref().map(|row| &row.source) {
            Some(Source::Rule(file, rule)) => {
                let here = rule.project.is_some() || self.root.as_ref().is_some_and(|root| *file == rules::project_file(root));
                (rule.target, rule.effect, here, rule.patterns.join("\n"))
            }
            Some(Source::Listed(scope, pattern)) => (Target::Command, Effect::Allow, matches!(scope, Scope::Project(_)), pattern.clone()),
            _ => (Target::Command, Effect::Allow, self.root.is_some(), String::new()),
        };
        input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        self.form =
            Some(Form { editing: row.map(|row| row.source), target, effect, project: project && self.root.is_some(), input, error: None });
        cx.notify();
    }

    /// Save the form: the new rule where it goes, the edited one replaced.
    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        let text = form.input.read(cx).value().to_string();
        let patterns = form_patterns(&text);
        if patterns.is_empty() {
            form.error = Some(match form.target {
                Target::Command => "Write a command, or a pattern with *.".to_owned(),
                Target::Site => "Write a website, like docs.rs.".to_owned(),
            });
            cx.notify();
            return;
        }
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        // A rule for this project is the user's own, for its folder; one
        // committed with the project is edited where it is.
        let (file, root) = match (&self.root, form.project, &form.editing) {
            (Some(root), true, Some(Source::Rule(old_file, _))) if *old_file == rules::project_file(root) => (old_file.clone(), None),
            (Some(root), true, _) => (rules::user_file(&agent_dir), Some(root)),
            _ => (rules::user_file(&agent_dir), None),
        };
        let old = match &form.editing {
            Some(Source::Rule(_, old)) => Some(old),
            _ => None,
        };
        let mut rule = form_rule(form.target, form.effect, patterns, old);
        if let Some(root) = root {
            rule = rules::for_project(&agent_dir, root, rule).1;
        }
        let result = match form.editing.take() {
            Some(Source::Rule(old_file, old)) if old_file == file => rules::replace(&file, &old, rule),
            Some(source) => {
                remove(&source, cx);
                rules::add(&file, rule)
            }
            None => rules::add(&file, rule),
        };
        match result {
            Ok(()) => self.form = None,
            Err(error) => {
                if let Some(form) = &mut self.form {
                    form.error = Some(format!("Couldn't save it: {error}"));
                }
            }
        }
        cx.notify();
    }
}

/// A rule's row.
fn rule_row(file: &Path, rule: &Rule, scope: &str, usage: &Usage, now: u64) -> Row {
    let uses: u64 = rule.patterns.iter().filter_map(|pattern| usage.counts.get(pattern)).sum();
    let age = now.saturating_sub(rule.added);
    let fresh = rule.added > 0 && age < 10 * 60;
    let when = if age < 60 { "just now".to_owned() } else { format!("{} ago", crate::tasks::age(Duration::from_secs(age), true)) };
    let meta = match (rule.effect, rule.target, &rule.from) {
        (_, _, _) if rule.once => "allowed once, then gone".to_owned(),
        (Effect::Deny, _, _) => with_uses("told no without asking you".to_owned(), uses),
        (Effect::Allow, Target::Site, None) => with_uses("reading only".to_owned(), uses),
        (Effect::Allow, _, Some(task)) if fresh => format!("added {when} from {task}"),
        (Effect::Allow, _, Some(_)) if uses > 0 => format!("used {uses} times"),
        (Effect::Allow, _, Some(task)) => format!("added {when} from {task}"),
        (Effect::Allow, _, None) => with_uses("added by you".to_owned(), uses),
    };
    let kind = match rule.target {
        Target::Site => Filter::Internet,
        Target::Command if rule.patterns.iter().all(|pattern| pattern.starts_with("git ")) => Filter::Git,
        Target::Command => Filter::Commands,
    };
    Row {
        group: if rule.effect == Effect::Allow { Group::Allowed } else { Group::Never },
        icon: if rule.target == Target::Site { IconName::Globe } else { IconName::Terminal },
        code: rule.patterns.clone(),
        label: String::new(),
        meta: Some(meta),
        fresh,
        scope: Some(scope.to_owned()),
        kind,
        source: Source::Rule(file.to_path_buf(), rule.clone()),
    }
}

fn with_uses(text: String, uses: u64) -> String {
    match uses {
        0 => text,
        1 => format!("{text} · used once"),
        n => format!("{text} · used {n} times"),
    }
}

/// Remove what `source` is: the rule, the listed command, or the kind of
/// action's Allow or Never (back to Ask).
fn remove(source: &Source, cx: &mut App) {
    match source {
        Source::Rule(file, rule) => {
            let _ = rules::remove(file, rule);
            cx.refresh_windows();
        }
        Source::Listed(scope, pattern) => {
            let mut listed: Vec<String> =
                store::own(ids::ALLOWED_COMMANDS, scope).and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default();
            listed.retain(|known| known != pattern);
            store::set(ids::ALLOWED_COMMANDS, scope, (!listed.is_empty()).then(|| json!(listed)), cx);
        }
        Source::Policy(id, scope) => {
            // The project's own value goes; at the user's, Ask.
            let value = match scope {
                Scope::Project(_) => None,
                Scope::User => Some(Value::from("ask")),
            };
            store::set(id, scope, value, cx);
        }
        Source::Fixed => {}
    }
}

impl Render for RulesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let rows = self.rows();
        let shown: Vec<(usize, &Row)> = rows.iter().enumerate().filter(|(_, row)| row.shown(self.filter, &self.query)).collect();
        let project = self.project_name();
        let back = h_flex()
            .id("rules-back")
            .flex_none()
            .self_start()
            .gap(px(4.))
            .py(px(3.))
            .pl(px(6.))
            .pr(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border_strong)
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .child(Icon::new(IconName::ChevronLeft).size(px(12.)).text_color(t.text))
            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child("Agents"))
            .on_click(|_, _, cx| close(cx));
        let head = v_flex()
            .w_full()
            .gap(px(6.))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(10.))
                    .child(div().text_size(px(20.)).line_height(px(24.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Permission rules"))
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .id("rules-ran")
                            .gap(px(4.))
                            .cursor_pointer()
                            .child(Icon::new(IconName::RotateCcwClock).size(px(15.)).text_color(t.blue))
                            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.blue).child("What agents ran this week"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ran = !this.ran;
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex()
                            .id("rules-add")
                            .gap(px(5.))
                            .py(px(3.))
                            .px(px(10.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(t.border_strong)
                            .cursor_pointer()
                            .hover(|this| this.bg(t.surface_hover))
                            .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text))
                            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child("Add a rule"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_form(None, window, cx))),
                    ),
            )
            .child(div().w_full().text_size(px(13.)).line_height(px(19.)).text_color(t.text_muted).child(match &project {
                Some(name) => format!(
                    "What agents can do without asking you. Rules you add with Always allow land here, and stay yours: they aren't saved in the project. Rules committed in {name}'s .dove/permissions.json apply once you say yes for it in Settings › Projects."
                ),
                None => "What agents can do without asking you. Rules you add with Always allow land here.".to_owned(),
            }));
        let filter = self.filter;
        let tools = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(10.))
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(160.))
                    .max_w(px(260.))
                    .h(px(32.))
                    .gap(px(7.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(t.border_default)
                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_faint))
                    .child(div().flex_1().min_w_0().text_size(px(12.5)).child(Input::new(&self.search).appearance(false))),
            )
            .child(h_flex().flex_none().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.surface_subtle).children(FILTERS.iter().map(
                |(option, label)| {
                    let on = *option == filter;
                    let option = *option;
                    div()
                        .id(SharedString::from(format!("rules-filter-{label}")))
                        .py(px(3.))
                        .px(px(10.))
                        .rounded(px(5.))
                        .when(on, |this| this.bg(t.surface_active))
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .when(on, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!on, |this| this.text_color(t.text_secondary).cursor_pointer().hover(|this| this.bg(t.surface_hover)))
                        .child(*label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.filter = option;
                            cx.notify();
                        }))
                },
            )));
        let mut body: Vec<AnyElement> = vec![back.into_any_element(), head.into_any_element(), tools.into_any_element()];
        if self.ran {
            body.push(self.render_ran(&t));
        }
        if self.form.as_ref().is_some_and(|form| form.editing.is_none()) {
            body.push(self.render_form(&t, cx));
        }
        let groups: [(Group, IconName, f32, Hsla, &str, Option<&str>); 4] = [
            (Group::Allowed, IconName::CircleCheck, 12., t.green, "Allowed without asking", None),
            (Group::Asks, IconName::Eye, 15., t.yellow, "Always ask", Some("the default for anything not listed")),
            (Group::Never, IconName::Ban, 15., t.red, "Never allowed", None),
            (Group::BuiltIn, IconName::Lock, 15., t.text_muted, "Built in", None),
        ];
        for (group, icon, size, color, title, note) in groups {
            let members: Vec<(usize, &Row)> = shown.iter().filter(|(_, row)| row.group == group).copied().collect();
            if members.is_empty() {
                continue;
            }
            let count = members.len();
            let mut card_rows: Vec<AnyElement> = Vec::new();
            for (n, (ix, row)) in members.into_iter().enumerate() {
                let editing =
                    self.form.as_ref().is_some_and(|form| form.editing.as_ref() == Some(&row.source) && row.source != Source::Fixed);
                let element = if editing { self.render_form(&t, cx) } else { self.render_row(ix, row, &t, cx) };
                card_rows.push(
                    div()
                        .w_full()
                        .when(n + 1 < count, |this| this.border_b_1().border_color(t.border_subtle))
                        .child(element)
                        .into_any_element(),
                );
            }
            body.push(
                v_flex()
                    .w_full()
                    .gap(px(7.))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(7.))
                            .px(px(4.))
                            .child(Icon::new(icon).size(px(size)).text_color(color))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .line_height(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(title),
                            )
                            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(count.to_string()))
                            .child(div().flex_1())
                            .children(note.map(|note| div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(note))),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .rounded(px(10.))
                            .bg(t.surface_step(0.027))
                            .border_1()
                            .border_color(t.border_subtle)
                            .overflow_hidden()
                            .children(card_rows),
                    )
                    .into_any_element(),
            );
        }
        if shown.is_empty() {
            body.push(div().px(px(4.)).text_size(px(12.5)).text_color(t.text_muted).child("No rule matches.").into_any_element());
        }
        let pad_x = super::content_pad_x(f32::from(window.viewport_size().width));
        v_flex()
            .w_full()
            .max_w(px(724. + pad_x * 2.))
            .gap(px(14.))
            .pt(px(20.))
            .pb(px(40.))
            .px(px(pad_x))
            .child(v_flex().w_full().gap(px(14.)).children(body))
    }
}

impl RulesView {
    fn render_row(&self, ix: usize, row: &Row, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let hovered = self.hovered == Some(ix);
        let removable = row.source != Source::Fixed;
        let lit = t.surface_subtle;
        let code = (!row.code.is_empty()).then(|| {
            div()
                .flex_none()
                .py(px(2.))
                .px(px(6.))
                .rounded(px(4.))
                .bg(t.shade(0x40))
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .line_height(px(15.))
                .text_color(t.text)
                .child(row.code.join("  ·  "))
        });
        let label = row
            .code
            .is_empty()
            .then(|| div().flex_none().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(row.label.clone()));
        let meta = row.meta.clone().map(|meta| {
            div()
                .min_w_0()
                .truncate()
                .text_size(px(11.5))
                .line_height(px(14.))
                .text_color(if row.fresh { t.blue } else { t.text_muted })
                .child(meta)
        });
        let scope = row.scope.clone().map(|scope| {
            div()
                .flex_none()
                .py(px(1.))
                .px(px(7.))
                .rounded(px(5.))
                .bg(t.surface_subtle)
                .text_size(px(11.))
                .line_height(px(13.))
                .text_color(t.text_secondary)
                .child(scope)
        });
        let end: AnyElement = if removable {
            let source = row.source.clone();
            div()
                .id(("rules-remove", ix))
                .flex_none()
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .when(hovered, |this| this.bg(t.surface_active))
                .cursor_pointer()
                .child(if hovered {
                    Icon::new(IconName::Trash).size(px(13.)).text_color(t.text)
                } else {
                    Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted)
                })
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    remove(&source, cx);
                    cx.notify();
                }))
                .into_any_element()
        } else {
            Icon::new(IconName::Lock).size(px(15.)).text_color(t.text_faint).into_any_element()
        };
        let editable = matches!(row.source, Source::Rule(..) | Source::Listed(..));
        let row_for_form = row.clone();
        h_flex()
            .id(("rules-row", ix))
            .w_full()
            .h(px(38.))
            .gap(px(10.))
            .pl(px(14.))
            .pr(px(12.))
            .when(row.fresh, |this| this.bg(with_alpha(t.blue, 0x1a)))
            .when(hovered && !row.fresh, move |this| this.bg(lit))
            .when(editable, |this| this.cursor_pointer())
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let now = if *hovered {
                    Some(ix)
                } else if this.hovered == Some(ix) {
                    None
                } else {
                    this.hovered
                };
                if now != this.hovered {
                    this.hovered = now;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                if editable {
                    this.open_form(Some(row_for_form.clone()), window, cx);
                }
            }))
            .child(
                Icon::new(row.icon)
                    .size(px(if row.icon == IconName::Terminal || row.icon == IconName::Pencil { 13. } else { 15. }))
                    .text_color(t.text_secondary),
            )
            .children(code)
            .children(label)
            .children(meta)
            .child(div().flex_1())
            .children(scope)
            .child(end)
            .into_any_element()
    }

    /// Add a rule, or edit one: what (a command or a website), Allow or
    /// Never, the patterns, and where it applies.
    fn render_form(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = &self.form else { return div().into_any_element() };
        let project = self.project_name();
        let seg = |id: &'static str, options: Vec<(&'static str, bool, Box<dyn Fn(&mut Form)>)>, cx: &mut Context<Self>| {
            h_flex().flex_none().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.surface_subtle).children(options.into_iter().enumerate().map(
                |(n, (label, on, pick))| {
                    div()
                        .id((id, n))
                        .py(px(3.))
                        .px(px(10.))
                        .rounded(px(5.))
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .when(on, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!on, |this| this.text_color(t.text_secondary).cursor_pointer())
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(form) = &mut this.form {
                                pick(form);
                                form.error = None;
                            }
                            cx.notify();
                        }))
                },
            ))
        };
        let target = seg(
            "rules-form-target",
            vec![
                ("Command", form.target == Target::Command, Box::new(|form: &mut Form| form.target = Target::Command)),
                ("Website", form.target == Target::Site, Box::new(|form: &mut Form| form.target = Target::Site)),
            ],
            cx,
        );
        let effect = seg(
            "rules-form-effect",
            vec![
                ("Allow", form.effect == Effect::Allow, Box::new(|form: &mut Form| form.effect = Effect::Allow)),
                ("Never", form.effect == Effect::Deny, Box::new(|form: &mut Form| form.effect = Effect::Deny)),
            ],
            cx,
        );
        let mut scopes: Vec<(&'static str, bool, Box<dyn Fn(&mut Form)>)> = Vec::new();
        if project.is_some() {
            scopes.push(("This project", form.project, Box::new(|form: &mut Form| form.project = true)));
        }
        scopes.push(("All projects", !form.project, Box::new(|form: &mut Form| form.project = false)));
        let scope = seg("rules-form-scope", scopes, cx);
        let hint = match form.target {
            Target::Command => "Commands or patterns, one per line: cargo test *  ·  * stands for anything.",
            Target::Site => "Websites, one per line: docs.rs covers its subdomains, * any website.",
        };
        v_flex()
            .w_full()
            .gap(px(10.))
            .p(px(14.))
            .bg(t.surface_subtle)
            .child(h_flex().gap(px(10.)).child(target).child(effect).child(div().flex_1()).child(scope))
            .child(
                div()
                    .w_full()
                    .min_h(px(32.))
                    .px(px(10.))
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .rounded(px(7.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(t.border_default)
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .child(Textarea::new(&form.input).appearance(false)),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(14.))
                    .text_color(if form.error.is_some() { t.red } else { t.text_muted })
                    .child(form.error.clone().unwrap_or_else(|| hint.to_owned())),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(div().flex_1())
                    .child(crate::kit::Btn::new("rules-form-cancel", "Cancel").outline().on_click(cx.listener(|this, _, _, cx| {
                        this.form = None;
                        cx.notify();
                    })))
                    .child(
                        crate::kit::Btn::new("rules-form-save", if form.editing.is_some() { "Save" } else { "Add the rule" })
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
            .into_any_element()
    }

    /// What ran without asking this past week in this project: each
    /// command, address or file once, with how many times and when last.
    fn render_ran(&self, t: &Tokens) -> AnyElement {
        let usage = dove_agents::native::agent_dir().as_deref().map(rules::usage).unwrap_or_default();
        let ran = this_week(&usage, self.root.as_deref(), rules::now());
        let rows: Vec<AnyElement> = if ran.is_empty() {
            vec![
                div()
                    .py(px(10.))
                    .px(px(14.))
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child("Nothing ran without asking this week.")
                    .into_any_element(),
            ]
        } else {
            ran.into_iter()
                .take(40)
                .map(|(what, kind, times, last)| {
                    let icon = match kind.as_str() {
                        "site" => IconName::Globe,
                        "edit" => IconName::Pencil,
                        "delete" => IconName::Trash,
                        "tool" => IconName::Plug,
                        _ => IconName::Terminal,
                    };
                    let ago = crate::tasks::age(
                        UNIX_EPOCH
                            .checked_add(Duration::from_secs(last))
                            .and_then(|at| SystemTime::now().duration_since(at).ok())
                            .unwrap_or_default(),
                        true,
                    );
                    h_flex()
                        .w_full()
                        .h(px(32.))
                        .gap(px(10.))
                        .pl(px(14.))
                        .pr(px(12.))
                        .child(Icon::new(icon).size(px(13.)).text_color(t.text_secondary))
                        .child(
                            div().min_w_0().truncate().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text).child(what),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(format!("{} · {ago} ago", if times == 1 { "once".to_owned() } else { format!("{times} times") })),
                        )
                        .into_any_element()
                })
                .collect()
        };
        v_flex()
            .w_full()
            .gap(px(7.))
            .child(
                h_flex()
                    .gap(px(7.))
                    .px(px(4.))
                    .child(Icon::new(IconName::RotateCcwClock).size(px(15.)).text_color(t.text_secondary))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Ran without asking this week"),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .rounded(px(10.))
                    .bg(t.surface_step(0.027))
                    .border_1()
                    .border_color(t.border_subtle)
                    .overflow_hidden()
                    .children(rows),
            )
            .into_any_element()
    }
}

/// What ran in `root` (or its task worktrees) this past week: each thing
/// once, newest first, with how many times and when last (Unix seconds).
fn this_week(usage: &Usage, root: Option<&Path>, now: u64) -> Vec<(String, String, usize, u64)> {
    let since = now.saturating_sub(7 * 24 * 60 * 60);
    let ours = root.map(crate::tasks::in_project);
    let mut out: Vec<(String, String, usize, u64)> = Vec::new();
    let here = |ran: &&rules::Ran| ours.as_ref().is_none_or(|ours| ran.project.as_deref().is_some_and(ours));
    for ran in usage.ran.iter().rev().filter(|ran| ran.at >= since && here(ran)) {
        match out.iter_mut().find(|(what, kind, _, _)| *what == ran.what && *kind == ran.kind) {
            Some(known) => known.2 += 1,
            None => out.push((ran.what.clone(), ran.kind.clone(), 1, ran.at)),
        }
    }
    out
}

/// The form's patterns: one per line (a command may hold commas).
fn form_patterns(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|pattern| !pattern.is_empty()).map(str::to_owned).collect()
}

/// The rule the form saves; an edited rule keeps where it came from, when
/// it was added and, still an Allow, that it allows once.
fn form_rule(target: Target, effect: Effect, patterns: Vec<String>, old: Option<&Rule>) -> Rule {
    let mut rule = Rule::new(target, effect, patterns, old.and_then(|old| old.from.clone()));
    if let Some(old) = old {
        rule.added = old.added;
        rule.once = old.once && effect == Effect::Allow;
    }
    rule
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    fn rule(effect: Effect, patterns: &[&str], from: Option<&str>, added: u64) -> Rule {
        Rule {
            target: Target::Command,
            effect,
            patterns: patterns.iter().map(|p| (*p).to_owned()).collect(),
            from: from.map(Into::into),
            added,
            once: false,
            project: None,
        }
    }

    #[test]
    fn rows_say_where_a_rule_came_from_and_how_it_was_used() {
        let mut usage = Usage::default();
        usage.counts.insert("cargo check *".into(), 100);
        usage.counts.insert("cargo clippy *".into(), 12);
        let file = Path::new("x/permissions.json");
        let fresh =
            rule_row(file, &rule(Effect::Allow, &["cargo bench -p dove-git *"], Some("gutter debounce"), 1000), "dove", &usage, 1010);
        assert_eq!(fresh.meta.as_deref(), Some("added just now from gutter debounce"));
        assert!(fresh.fresh);
        let used =
            rule_row(file, &rule(Effect::Allow, &["cargo check *", "cargo clippy *"], Some("t"), 10), "All projects", &usage, 100_000);
        assert_eq!(used.meta.as_deref(), Some("used 112 times"));
        assert!(!used.fresh);
        let mine = rule_row(file, &rule(Effect::Allow, &["cargo test *"], None, 10), "dove", &usage, 100_000);
        assert_eq!(mine.meta.as_deref(), Some("added by you"));
        let never = rule_row(file, &rule(Effect::Deny, &["git push --force *"], None, 10), "All projects", &usage, 100_000);
        assert_eq!((never.group, never.kind), (Group::Never, Filter::Git));
        assert_eq!(never.meta.as_deref(), Some("told no without asking you"));
    }

    #[test]
    fn filters_and_search_narrow_the_rows() {
        let usage = Usage::default();
        let row = rule_row(Path::new("p"), &rule(Effect::Allow, &["git log *"], None, 0), "dove", &usage, 0);
        assert!(row.shown(Filter::Git, ""));
        assert!(row.shown(Filter::Commands, ""), "git commands are commands too");
        assert!(!row.shown(Filter::Internet, ""));
        assert!(row.shown(Filter::All, "LOG"));
        assert!(!row.shown(Filter::All, "cargo"));
    }

    #[test]
    fn the_week_counts_each_thing_once_for_this_project() {
        let ran = |at: u64, what: &str, project: &str| rules::Ran {
            at,
            what: what.into(),
            kind: "command".into(),
            project: Some(PathBuf::from(project)),
            pattern: None,
        };
        let usage = Usage {
            counts: Default::default(),
            ran: vec![ran(10, "cargo test", "/a"), ran(20, "cargo test", "/a"), ran(30, "ls", "/b"), ran(40, "cargo fmt", "/a")],
        };
        let week = this_week(&usage, Some(Path::new("/a")), 100);
        assert_eq!(week, [("cargo fmt".to_owned(), "command".to_owned(), 1, 40), ("cargo test".to_owned(), "command".to_owned(), 2, 20)]);
        // A task on a branch of its own runs in the project's task worktree.
        let tree = crate::shell::branches::task_trees(Path::new("/a")).join("task-login-bug");
        let usage = Usage { counts: Default::default(), ran: vec![ran(50, "cargo build", &tree.to_string_lossy()), ran(60, "ls", "/b")] };
        let week = this_week(&usage, Some(Path::new("/a")), 100);
        assert_eq!(week, [("cargo build".to_owned(), "command".to_owned(), 1, 50)]);
    }

    #[test]
    fn an_edited_rule_keeps_its_commands_and_what_it_was() {
        let text = rule(Effect::Allow, &["cargo test --features a,b", "cargo fmt"], None, 0).patterns.join("\n");
        let patterns = form_patterns(&text);
        assert_eq!(patterns, ["cargo test --features a,b", "cargo fmt"], "a comma stays in its command");
        let mut old = rule(Effect::Allow, &["cargo test --features a,b"], Some("gutter debounce"), 1000);
        old.once = true;
        let saved = form_rule(Target::Command, Effect::Allow, patterns.clone(), Some(&old));
        assert_eq!((saved.from.as_deref(), saved.added, saved.once), (Some("gutter debounce"), 1000, true));
        assert_eq!(saved.patterns, patterns);
        assert!(!form_rule(Target::Command, Effect::Deny, patterns.clone(), Some(&old)).once, "a Never isn't once");
        let new = form_rule(Target::Command, Effect::Allow, patterns, None);
        assert!(new.from.is_none() && !new.once);
    }
}
