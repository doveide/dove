//! The registry's values, layered and backed by the GPUI-free `dove-config`
//! engine:
//!
//! - User settings live in `<config>/dove/settings.jsonc` (falling back
//!   seamlessly to existing `settings.json` files) with comments and trailing
//!   commas preserved verbatim on UI edits via tree-sitter surgical edits.
//! - Project settings live in `<project root>/.dove/settings.jsonc` (or
//!   `.dove/settings.json`).
//! - Resolution follows `Default -> User -> OS -> Project -> Language` with
//!   per-field fallible validation, in-memory versioned migrations, and
//!   deduplicated structured diagnostics.
//! - A global `notify` OS file watcher ([`start_watcher`]) hot-reloads
//!   external edits everywhere (not only when Settings is open) and fires
//!   `on_change` only for keys that actually changed.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, LazyLock, Mutex, Once, PoisonError},
    time::SystemTime,
};

use anyhow::Result;
use dove_config::{
    ConfigChanged, ConfigDiagnostic, ConfigLayer, ConfigWatcher, DynamicEnumKind, LayerScope, MergeStrategy, MigrationReport,
    ResolveContext, ResolvedValue, SchemaEntry, SchemaKind, diagnostics, jsonc, layers, migrations, paths,
};
use gpui_kit::{App, Global};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::registry::{self, Control, Def, Setting};

type Values = Map<String, Value>;

/// Where a change goes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The user's settings: every project.
    User,
    /// This project's `.dove/settings.jsonc` (or `.dove/settings.json`).
    Project(PathBuf),
}

impl Scope {
    /// The project root, for a project scope.
    pub fn root(&self) -> Option<&Path> {
        match self {
            Scope::User => None,
            Scope::Project(root) => Some(root),
        }
    }
}

/// Bumped after every write and reload: observe it
/// (`cx.observe_global::<Changed>`) to follow settings.
#[derive(Clone, Copy, Debug, Default)]
pub struct Changed {
    pub revision: u64,
}

impl Global for Changed {}

/// Holds the global OS file watcher alive for the lifetime of the app.
struct GlobalWatcher {
    _watcher: Arc<ConfigWatcher>,
}
impl Global for GlobalWatcher {}

/// Shared reference to the active OS watcher so background writers and
/// `with_project` can register project directories and suppress self-echoes.
static WATCHER: LazyLock<Mutex<Option<Arc<ConfigWatcher>>>> = LazyLock::new(Mutex::default);

/// Build a [`SchemaEntry`] from a UI [`Setting`] declaration so validation,
/// layered merge, and Draft 2019-09 JSON Schema generation all share one truth.
pub fn schema_entry(setting: &Setting) -> SchemaEntry {
    let kind = match setting.id {
        // Keep GUI schema validation in sync with every effort level `dove-agent` / `flock` accepts.
        "ai.effort" => SchemaKind::Enum {
            values: ["off", "auto", "low", "medium", "high", "xhigh", "max"].into_iter().map(Value::from).collect(),
            descriptions: Vec::new(),
        },
        "ai.lead_effort" => SchemaKind::Enum {
            values: ["off", "low", "medium", "high", "xhigh", "max"].into_iter().map(Value::from).collect(),
            descriptions: Vec::new(),
        },
        _ => match setting.control {
            Control::Toggle => SchemaKind::Bool,
            Control::Select(choices) | Control::Segmented(choices) => SchemaKind::Enum {
                values: choices.iter().map(|c| c.value.value()).collect(),
                descriptions: choices
                    .iter()
                    .map(|c| if c.description.is_empty() { c.label.to_owned() } else { format!("{}: {}", c.label, c.description) })
                    .collect(),
            },
            Control::Number { min, max, .. } => match setting.default {
                Def::Int(_) => SchemaKind::Int { min: Some(min as i64), max: Some(max as i64) },
                _ => SchemaKind::Float { min: Some(min), max: Some(max) },
            },
            Control::Chips { .. } => SchemaKind::StringList,
            Control::Text { .. } => SchemaKind::String,
            _ => match setting.id {
                "appearance.theme" => SchemaKind::Any,
                "ai.starred_models" | "ai.disconnected" | "ai.env_connected" => SchemaKind::StringList,
                "terminal.shell"
                | "editor.language_servers"
                | "appearance.code_layout"
                | "appearance.theme_overrides"
                | "desktop_dock.settings"
                | "ai.provider_budgets"
                | "ai.shown_models"
                | "ai.roles"
                | "keyboard.bindings"
                | "vim.map" => SchemaKind::Object,
                _ => match setting.default {
                    Def::Bool(_) => SchemaKind::Bool,
                    Def::Int(_) => SchemaKind::Int { min: None, max: None },
                    Def::Float(_) => SchemaKind::Float { min: None, max: None },
                    Def::Str(_) => SchemaKind::String,
                    Def::Strs(_) => SchemaKind::StringList,
                    Def::Null => SchemaKind::Any,
                },
            },
        },
    };

    let dynamic_enum = match setting.id {
        "appearance.theme" => Some(DynamicEnumKind::Theme),
        "appearance.code_font" | "terminal.font" => Some(DynamicEnumKind::Font),
        _ => None,
    };

    let page = setting.page.def().title;
    let mut description = format!("{}: {}.", crate::pages::settings::json::hint(setting), setting.label);
    if !setting.description.is_empty() {
        description.push(' ');
        description.push_str(setting.description);
    }
    description.push_str(&format!(" Same as Settings \u{203a} {page} \u{203a} {}.", setting.label));
    if setting.project {
        description.push_str(" A project can set its own in .dove/settings.jsonc.");
    }

    let trust_gated = setting.id.starts_with("agents.allow.") || setting.id == "agents.allowed_commands";

    SchemaEntry {
        id: setting.id.to_owned(),
        description,
        default: setting.default.value(),
        kind,
        merge: if setting.adds { MergeStrategy::ExtendingVec } else { MergeStrategy::Replace },
        project_allowed: setting.project,
        trust_gated,
        legacy: setting.legacy.map(str::to_owned),
        dynamic_enum,
    }
}

/// All registry settings converted to [`SchemaEntry`] (including structured
/// `Def::Null` value settings like `terminal.shell`, `editor.language_servers`,
/// `appearance.code_layout`, `desktop_dock.settings`, `keyboard.bindings`).
pub fn all_schema_entries() -> Vec<SchemaEntry> {
    let mut entries: Vec<SchemaEntry> = registry::all()
        .filter(|s| {
            s.has_value()
                || matches!(
                    s.id,
                    "terminal.shell"
                        | "editor.language_servers"
                        | "appearance.code_layout"
                        | "appearance.theme_overrides"
                        | "desktop_dock.settings"
                        | "ai.provider_budgets"
                        | "ai.shown_models"
                        | "ai.starred_models"
                        | "ai.disconnected"
                        | "ai.env_connected"
                        | "ai.roles"
                        | "agents.approval_mode"
                        | "agents.isolation_merge"
                        | "keyboard.bindings"
                        | "vim.map"
                )
        })
        .map(schema_entry)
        .collect();
    // Structured `"vim"` object and `"vim_mode"` compatibility alias in `settings.jsonc`.
    entries.push(SchemaEntry {
        id: "vim".to_owned(),
        description: "Vim configuration object (`enabled`, `leader`, `clipboard`, `timeout_ms`, `smartcase`, `highlight_yank_ms`, `use_regex_search`, `relative_line_numbers`, `scrolloff`, `map`). Alternative to flat `vim.*` keys.".to_owned(),
        default: Value::Null,
        kind: SchemaKind::Object,
        merge: MergeStrategy::Replace,
        project_allowed: false,
        trust_gated: false,
        legacy: None,
        dynamic_enum: None,
    });
    entries.push(SchemaEntry {
        id: "vim_mode".to_owned(),
        description: "Compatibility alias for `vim.enabled` (enables Vim modal editing).".to_owned(),
        default: Value::Bool(false),
        kind: SchemaKind::Bool,
        merge: MergeStrategy::Replace,
        project_allowed: false,
        trust_gated: false,
        legacy: None,
        dynamic_enum: None,
    });
    // Also include any GPUI-free settings registered via `inventory::submit!`.
    for spec in dove_config::registered_specs() {
        if !entries.iter().any(|e| e.id == spec.id) {
            entries.push(SchemaEntry::from(spec));
        }
    }
    entries
}

static SCHEMA_MAP: LazyLock<HashMap<String, SchemaEntry>> =
    LazyLock::new(|| all_schema_entries().into_iter().map(|entry| (entry.id.clone(), entry)).collect());

/// A settings file's modified time and length when dove read it (None:
/// there was none), to tell a write from outside dove since.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

#[derive(Default)]
struct Cache {
    /// The validated, in-memory-migrated user settings.
    user: Option<Values>,
    /// The user file's stamp when [`Self::user`] was read.
    user_stamp: Stamp,
    /// Monotonic generation bumped on every in-memory user edit so an earlier
    /// async write finishing later never overwrites a newer edit in `user`.
    user_gen: u64,
    /// Per-field validation warnings for the user settings file.
    user_diagnostics: Vec<ConfigDiagnostic>,
    /// In-memory migration report for the user settings file.
    user_migration: MigrationReport,
    /// Each project's validated `.dove/settings.jsonc` (or `.json`).
    projects: HashMap<PathBuf, Values>,
    /// Each project file's stamp when it was read or written.
    project_stamps: HashMap<PathBuf, Stamp>,
    /// Monotonic generation per project bumped on every in-memory project edit.
    project_gens: HashMap<PathBuf, u64>,
    /// Why a project's file can't be read (syntax error), while it can't.
    project_errors: HashMap<PathBuf, String>,
    /// Per-field validation warnings for each project's settings file.
    project_diagnostics: HashMap<PathBuf, Vec<ConfigDiagnostic>>,
    /// What the user file and each project file held when dove first read
    /// them: a setting that needs a restart has taken effect only if its
    /// value is still that.
    launch_user: Option<Values>,
    launch_projects: HashMap<PathBuf, Values>,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

/// Serialized background disk writes for user and project settings files so
/// UI interactions never block on filesystem I/O.
enum WriteOp {
    User { setting: &'static Setting, value: Option<Value>, generation: u64 },
    Project { setting: &'static Setting, root: PathBuf, value: Option<Value>, generation: u64 },
}

#[derive(Default)]
struct WriterQueue {
    ops: VecDeque<WriteOp>,
    in_flight: bool,
}

struct SettingsWriter {
    queue: Mutex<WriterQueue>,
    wakeup: Condvar,
}

static WRITER_STATE: LazyLock<SettingsWriter> =
    LazyLock::new(|| SettingsWriter { queue: Mutex::new(WriterQueue::default()), wakeup: Condvar::new() });
static WRITER_THREAD: Once = Once::new();

fn ensure_writer() {
    WRITER_THREAD.call_once(|| {
        let _ = std::thread::Builder::new().name("dove-settings-writer".into()).spawn(writer_loop);
    });
}

fn writer_loop() {
    loop {
        let op = {
            let mut queue = WRITER_STATE.queue.lock().unwrap_or_else(PoisonError::into_inner);
            while queue.ops.is_empty() {
                queue.in_flight = false;
                WRITER_STATE.wakeup.notify_all();
                queue = WRITER_STATE.wakeup.wait(queue).unwrap_or_else(PoisonError::into_inner);
            }
            queue.in_flight = true;
            queue.ops.pop_front().expect("checked non-empty")
        };

        let result = match op {
            WriteOp::User { setting, value, generation } => persist_user_op(setting, value, Some(generation)),
            WriteOp::Project { setting, root, value, generation } => persist_project_op(setting, &root, value, Some(generation)),
        };
        if let Err(err) = result {
            log::warn!("could not save setting: {err:#}");
        }
    }
}

fn enqueue_write(op: WriteOp) {
    ensure_writer();
    let mut queue = WRITER_STATE.queue.lock().unwrap_or_else(PoisonError::into_inner);
    queue.ops.push_back(op);
    WRITER_STATE.wakeup.notify_all();
}

/// Wait until all pending background settings writes have been flushed to disk.
pub fn flush() {
    let mut queue = WRITER_STATE.queue.lock().unwrap_or_else(PoisonError::into_inner);
    while !queue.ops.is_empty() || queue.in_flight {
        queue = WRITER_STATE.wakeup.wait(queue).unwrap_or_else(PoisonError::into_inner);
    }
}

/// Start the global OS file watcher (`notify`) for user and project settings
/// files. External edits hot-reload automatically regardless of which tab is
/// open and trigger `on_change` only for the keys that actually changed.
pub fn start_watcher(cx: &mut App) {
    if cx.has_global::<GlobalWatcher>() {
        return;
    }
    let (tx, rx) = smol::channel::unbounded::<ConfigChanged>();
    let watcher = match ConfigWatcher::start(super::config_dir(), move |event| {
        let _ = tx.try_send(event);
    }) {
        Ok(w) => Arc::new(w),
        Err(err) => {
            log::warn!("could not start global settings watcher: {err:#}");
            return;
        }
    };
    // Watch any projects already loaded before the watcher started.
    {
        let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        for root in cache.projects.keys() {
            if has_project_settings(root) {
                watcher.watch_project(root);
            }
        }
    }
    *WATCHER.lock().unwrap_or_else(PoisonError::into_inner) = Some(watcher.clone());
    cx.set_global(GlobalWatcher { _watcher: watcher });

    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            cx.update(|cx| apply_external_change(&event, cx));
        }
    })
    .detach();
}

/// Reload settings after an external filesystem event and fire `on_change`
/// only for the keys in `event.changed_keys` (or all if a parse error appeared
/// or cleared). Comment- or whitespace-only saves skip `on_change` fan-out.
fn apply_external_change(event: &ConfigChanged, cx: &mut App) {
    let had_error = super::user_file_error().is_some();
    {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.user = None;
        cache.projects.clear();
        cache.project_stamps.clear();
        cache.project_errors.clear();
        cache.project_diagnostics.clear();
    }
    // Re-read user settings immediately so `user_file_error()` and diagnostics are fresh.
    with_user(|_, _| ());
    let has_error = super::user_file_error().is_some();

    changed(cx);

    if event.parse_error_changed || had_error != has_error {
        for setting in registry::all() {
            if let Some(run) = setting.on_change {
                run(cx);
            }
        }
    } else if !event.changed_keys.is_empty() {
        for setting in registry::all() {
            let affected = event.changed_keys.contains(setting.id)
                || setting.legacy.is_some_and(|ptr| {
                    let top = ptr.trim_start_matches('/').split('/').next().unwrap_or_default();
                    event.changed_keys.contains(top)
                });
            if affected && let Some(run) = setting.on_change {
                run(cx);
            }
        }
        if event.changed_keys.contains("vim_mode") || event.changed_keys.contains("vim") {
            crate::vim::settings::sync(cx);
        }
    }
}

/// A project's settings file (`.dove/settings.jsonc`, falling back to
/// `.dove/settings.json` when only that file exists).
pub fn project_file(root: &Path) -> PathBuf {
    paths::project_settings_file(root)
}

/// Whether dove reads and writes the own settings of the project at
/// `root`: not for a project on an SSH host, whose file is on the host
/// (`dove-ssh:<alias>/…` resolves nowhere here) and can't be kept there yet.
pub fn has_project_settings(root: &Path) -> bool {
    !crate::remote::fs::is_ssh_path(root)
}

/// The user's settings file (`settings.jsonc`, falling back to existing
/// `settings.json`).
pub fn user_file() -> PathBuf {
    super::settings_path()
}

/// Create a minimal sparse `settings.jsonc` if no user settings file exists
/// yet. Never dumps default fields into the file.
pub fn ensure_user_file() -> Result<()> {
    flush();
    let _write_guard = paths::lock_settings_write();
    let path = user_file();
    if !path.exists() {
        super::write_text_atomic(&path, paths::STARTER_SETTINGS_JSONC)?;
        if let Some(watcher) = WATCHER.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            watcher.record_internal_write(&path);
        }
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.user_stamp = stamp(&path);
    }
    Ok(())
}

/// A snapshot of the raw (migrated, validated) key-value map in the user's
/// settings file.
pub fn user_raw_values() -> Values {
    with_user(|user, _| user.clone())
}

/// Deduplicated per-field validation warnings for the user settings file.
pub fn user_diagnostics() -> Vec<ConfigDiagnostic> {
    with_user(|_, _| ());
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).user_diagnostics.clone()
}

/// Deduplicated per-field validation warnings for the project at `root`.
pub fn project_diagnostics(root: &Path) -> Vec<ConfigDiagnostic> {
    with_project(root, |_, _| ());
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).project_diagnostics.get(root).cloned().unwrap_or_default()
}

/// Whether the user's settings file contains legacy keys that can be
/// explicitly migrated via [`migrate_user_file`].
pub fn needs_migration() -> bool {
    with_user(|_, _| ());
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).user_migration.needs_migration()
}

/// Explicitly migrate legacy keys in the user's settings file on disk (creates
/// a `.bak` backup first and preserves comments via surgical JSONC edits).
pub fn migrate_user_file(cx: &mut App) -> Result<MigrationReport> {
    flush();
    let path = user_file();
    let report = migrations::migrate_file(&path)?;
    if let Some(watcher) = WATCHER.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        watcher.record_internal_write(&path);
    }
    reload(cx);
    Ok(report)
}

fn load_and_validate_user() -> (Values, Vec<ConfigDiagnostic>, MigrationReport, Stamp) {
    let path = user_file();
    let file_stamp = stamp(&path);
    let source_text = std::fs::read_to_string(&path).ok();
    let mut raw = super::user_values();
    let report = migrations::migrate_in_memory(&mut raw);
    let (valid, diags) = diagnostics::validate_layer(&path, &raw, source_text.as_deref(), |id| SCHEMA_MAP.get(id));
    for d in &diags {
        log::warn!("settings diagnostic in {}: {}", path.display(), d.summary());
    }
    (valid, diags, report, file_stamp)
}

fn with_user<R>(f: impl FnOnce(&Values, &Values) -> R) -> R {
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.user.is_none() {
        let (valid, diags, report, file_stamp) = load_and_validate_user();
        cache.user_stamp = file_stamp;
        cache.user_diagnostics = diags;
        cache.user_migration = report;
        cache.launch_user.get_or_insert_with(|| valid.clone());
        cache.user = Some(valid);
    }
    let Cache { user: Some(user), launch_user: Some(launch), .. } = &*cache else { unreachable!("both are set above") };
    f(user, launch)
}

fn with_project<R>(root: &Path, f: impl FnOnce(&Values, &Values) -> R) -> R {
    let mut newly_watched = false;
    let out = {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        let cache = &mut *cache;
        let errors = &mut cache.project_errors;
        let stamps = &mut cache.project_stamps;
        let diags_map = &mut cache.project_diagnostics;
        let values = cache.projects.entry(root.to_path_buf()).or_insert_with(|| {
            newly_watched = true;
            if !has_project_settings(root) {
                return Values::new();
            }
            let path = project_file(root);
            stamps.insert(root.to_path_buf(), stamp(&path));
            match super::read_settings_file_with_text(&path) {
                Ok((source_text, Some(raw))) => {
                    let (valid, diags) = diagnostics::validate_layer(&path, &raw, source_text.as_deref(), |id| SCHEMA_MAP.get(id));
                    for d in &diags {
                        log::warn!("project settings diagnostic in {}: {}", path.display(), d.summary());
                    }
                    if !diags.is_empty() {
                        diags_map.insert(root.to_path_buf(), diags);
                    }
                    valid
                }
                Ok((_, None)) => Values::new(),
                Err(why) => {
                    errors.insert(root.to_path_buf(), why);
                    Values::new()
                }
            }
        });
        let launch = cache.launch_projects.entry(root.to_path_buf()).or_insert_with(|| values.clone());
        f(values, launch)
    };
    if newly_watched
        && has_project_settings(root)
        && let Some(watcher) = WATCHER.lock().unwrap_or_else(PoisonError::into_inner).clone()
    {
        watcher.watch_project(root);
    }
    out
}

/// The user's own value of `setting`: its dotted key, else where an older
/// dove kept it. None: the default applies.
fn user_of(setting: &Setting, user: &Values) -> Option<Value> {
    let os_key = format!("os.{}", layers::current_os());
    let os_override = user.get(&os_key).and_then(Value::as_object).and_then(|m| m.get(setting.id)).filter(|v| !v.is_null()).cloned();
    os_override.or_else(|| {
        user.get(setting.id)
            .cloned()
            .or_else(|| setting.legacy.and_then(|pointer| Value::Object(user.clone()).pointer(pointer).cloned()))
            .filter(|value| !value.is_null())
    })
}

/// The project's own value of `setting`, when the setting allows one.
fn project_of(setting: &Setting, project: &Values) -> Option<Value> {
    setting.project.then(|| project.get(setting.id).cloned()).flatten().filter(|value| !value.is_null())
}

/// The value that applies: the project's (when allowed and given), the
/// user's (including OS overrides), or the default.
pub fn resolve(setting: &Setting, user: &Values, project: Option<&Values>) -> Value {
    let own = project.and_then(|project| project_of(setting, project));
    let inherited = || user_of(setting, user).unwrap_or_else(|| setting.default.value());
    match own {
        // A list the project adds to: the user's items, then the project's
        // that aren't among them.
        Some(Value::Array(added)) if setting.adds => {
            let mut items = match inherited() {
                Value::Array(items) => items,
                _ => Vec::new(),
            };
            for item in added {
                if !items.contains(&item) {
                    items.push(item);
                }
            }
            Value::Array(items)
        }
        Some(own) => own,
        None => inherited(),
    }
}

/// Resolve `id` with full layered semantics (`Default -> User/Profile -> OS ->
/// Project -> Language [lang] -> CliOverlay`) and per-key provenance tracking.
pub fn resolve_with_provenance(id: &str, root: Option<&Path>, language: Option<&str>) -> ResolvedValue {
    let Some(entry) = SCHEMA_MAP.get(id) else {
        return ResolvedValue { value: Value::Null, source: LayerScope::Default, overridden: Vec::new() };
    };
    let user_vals = with_user(|user, _| user.clone());
    let mut config_layers = vec![ConfigLayer { scope: paths::user_layer_scope(), values: user_vals, is_project: false }];
    if let Some(root) = root.filter(|r| entry.project_allowed && has_project_settings(r)) {
        let proj_vals = with_project(root, |values, _| values.clone());
        config_layers.push(ConfigLayer { scope: LayerScope::Project(project_file(root)), values: proj_vals, is_project: true });
    }
    config_layers.extend(dove_config::cli_overlay_layers());
    let project_trusted = root.is_some_and(|r| dove_agent::permissions::trust::trusted(dove_agents::native::agent_dir().as_deref(), r));
    let ctx = ResolveContext { project_trusted, language, os: layers::current_os() };
    layers::resolve_key(entry, &config_layers, &ctx)
}

fn setting(id: &str) -> Option<&'static Setting> {
    let found = registry::find(id);
    debug_assert!(found.is_some(), "no setting {id} in the registry");
    found
}

/// The value of `id` that applies in the project at `root` (or for every
/// project with None), honoring repeatable `--config <file>` CLI overlays
/// (including `os.<current_os>` blocks inside overlays) without ever writing
/// them to disk.
pub fn value(id: &str, root: Option<&Path>) -> Value {
    let Some(setting) = setting(id) else {
        return Value::Null;
    };
    let project = root.filter(|_| setting.project).map(|root| with_project(root, |values, _| values.clone()));
    let (mut resolved, mut had_explicit) = with_user(|user, _| {
        let has_user = user_of(setting, user).is_some();
        let has_proj = project.as_ref().is_some_and(|p| project_of(setting, p).is_some());
        (resolve(setting, user, project.as_ref()), has_user || has_proj)
    });
    // Apply CLI `--config <file>` overlays on top (matching `layers::resolve_key` Pass 5).
    let strategy = if setting.adds { MergeStrategy::ExtendingVec } else { MergeStrategy::Replace };
    let os_key = current_os_key();
    for (_, overlay) in dove_config::cli_overlays() {
        if let Some(val) = overlay.get(setting.id).filter(|v| !v.is_null()) {
            resolved = if had_explicit { layers::merge_values(strategy, resolved, val.clone()) } else { val.clone() };
            had_explicit = true;
        }
        if let Some(val) = overlay.get(&os_key).and_then(Value::as_object).and_then(|m| m.get(setting.id)).filter(|v| !v.is_null()) {
            resolved = if had_explicit { layers::merge_values(strategy, resolved, val.clone()) } else { val.clone() };
            had_explicit = true;
        }
    }
    resolved
}

/// The value of `id` that applies in `root` for a specific `language` (honoring
/// `"[rust]": { ... }` language override blocks).
#[allow(dead_code)] // Used by language-aware editor/formatter consumers and tests.
pub fn value_for_language(id: &str, root: Option<&Path>, language: Option<&str>) -> Value {
    resolve_with_provenance(id, root, language).value
}

/// [`value`] as a `T`; the default (or `T::default()`) when the stored JSON
/// doesn't fit.
pub fn get<T: DeserializeOwned + Default>(id: &str, root: Option<&Path>) -> T {
    serde_json::from_value(value(id, root))
        .ok()
        .or_else(|| setting(id).and_then(|setting| serde_json::from_value(setting.default.value()).ok()))
        .unwrap_or_default()
}

/// The value `scope` itself sets for `id` (None: it inherits).
pub fn own(id: &str, scope: &Scope) -> Option<Value> {
    let setting = setting(id)?;
    match scope {
        Scope::User => with_user(|user, _| user_of(setting, user)),
        Scope::Project(root) => with_project(root, |values, _| project_of(setting, values)),
    }
}

/// The value that shows in `scope`: in a project, what applies there; for
/// every project, the user's value or the default.
pub fn shown(id: &str, scope: &Scope) -> Value {
    value(id, scope.root())
}

/// Whether `scope` sets `id` to something other than what it would inherit
/// (the row's blue dot): the user's value differs from the default; a
/// project sets its own value. A row with no default (Shell: the system's
/// shell) is changed once a value is stored; rows that hold none never are.
pub fn is_changed(setting: &Setting, scope: &Scope) -> bool {
    if matches!(setting.control, Control::Block(_) | Control::Header(_) | Control::Note(_) | Control::NoteWith(_)) {
        return false;
    }
    match scope {
        Scope::User => own(setting.id, scope).is_some_and(|value| !setting.default.matches(&value)),
        Scope::Project(_) => own(setting.id, scope).is_some(),
    }
}

/// Every setting the project at `root` sets, with its value.
pub fn project_values(root: &Path) -> Vec<(&'static Setting, Value)> {
    with_project(root, |values, _| {
        registry::all().filter_map(|setting| project_of(setting, values).map(|value| (setting, value))).collect()
    })
}

/// The settings that need a restart and no longer have the value dove
/// started with (for every project, or in the project at `root`).
pub fn awaiting_restart(root: Option<&Path>) -> Vec<&'static Setting> {
    let (user, launch_user) = with_user(|user, launch| (user.clone(), launch.clone()));
    let (project, launch_project) = match root {
        Some(root) => with_project(root, |values, launch| (Some(values.clone()), Some(launch.clone()))),
        None => (None, None),
    };
    registry::all()
        .filter(|setting| setting.restart.is_some())
        .filter(|setting| resolve(setting, &user, project.as_ref()) != resolve(setting, &launch_user, launch_project.as_ref()))
        .collect()
}

/// Write `id` in `scope`: `Some(value)` sets it, None resets it (the user's
/// to the default, a project's to the user's). Updates the in-memory cache
/// immediately, bumps [`Changed`], runs `on_change`, and applies a surgical
/// comment-preserving JSONC edit on a background thread.
pub fn set(id: &str, scope: &Scope, value: Option<Value>, cx: &mut App) {
    let Some(setting) = setting(id) else {
        return;
    };
    apply_in_memory_and_enqueue(setting, scope, value);
    changed(cx);
    if let Some(run) = setting.on_change {
        run(cx);
    }
}

fn apply_in_memory_and_enqueue(setting: &'static Setting, scope: &Scope, value: Option<Value>) {
    match scope {
        Scope::User => {
            // Ensure cache and syntax-error state are loaded before deciding whether to save.
            with_user(|_, _| ());
            if super::user_file_error().is_some() {
                log::warn!("skipping save of {} while settings file has a syntax error", setting.id);
                return;
            }
            let generation = {
                let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                cache.user_gen = cache.user_gen.saturating_add(1);
                if let Some(user) = cache.user.as_mut() {
                    user_edit(setting, user, value.clone());
                }
                cache.user_gen
            };
            enqueue_write(WriteOp::User { setting, value, generation });
        }
        Scope::Project(root) => {
            if !has_project_settings(root) {
                log::warn!("{} is on an SSH host: dove can't keep its own settings there yet", root.display());
                return;
            }
            with_project(root, |_, _| ());
            let generation = {
                let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                if cache.project_errors.contains_key(root) {
                    log::warn!("skipping save of {} while {} has a syntax error", setting.id, project_file(root).display());
                    return;
                }
                let gen_slot = cache.project_gens.entry(root.clone()).or_insert(0);
                *gen_slot = gen_slot.saturating_add(1);
                let generation = *gen_slot;
                let entry = cache.projects.entry(root.clone()).or_default();
                match &value {
                    Some(val) => {
                        entry.insert(setting.id.to_string(), val.clone());
                    }
                    None => {
                        entry.remove(setting.id);
                    }
                }
                generation
            };
            enqueue_write(WriteOp::Project { setting, root: root.clone(), value, generation });
        }
    }
}

fn current_os_key() -> String {
    format!("os.{}", layers::current_os())
}

fn has_os_override(user: &Values, id: &str) -> bool {
    let os_key = current_os_key();
    user.get(&os_key).and_then(Value::as_object).is_some_and(|m| m.get(id).is_some_and(|v| !v.is_null()))
}

/// Compute the effective key action (`Some(val)` to set, `None` to remove) for
/// `setting` in `user`, keeping the file sparse unless an older legacy key
/// forces writing the default value explicitly.
fn desired_user_value(setting: &Setting, user: &Values, value: Option<Value>) -> Option<Value> {
    let default = setting.default.value();
    let legacy = setting
        .legacy
        .and_then(|pointer| Value::Object(user.clone()).pointer(pointer).cloned())
        .filter(|old| !old.is_null() && *old != default);
    value.filter(|value| *value != default).or(legacy.map(|_| default))
}

/// Compute the desired value inside `os.<current_os>` when an OS override
/// already exists for `setting`: `None` removes the OS override, while
/// `Some(val)` keeps the OS override if it differs from what top-level/default
/// would supply (or removes it to stay sparse when it matches the default and
/// no top-level override exists).
fn desired_os_override_value(setting: &Setting, user: &Values, value: Option<Value>) -> Option<Value> {
    let val = value?;
    let base = user
        .get(setting.id)
        .cloned()
        .or_else(|| setting.legacy.and_then(|pointer| Value::Object(user.clone()).pointer(pointer).cloned()))
        .filter(|v| !v.is_null())
        .unwrap_or_else(|| setting.default.value());
    if val == base { None } else { Some(val) }
}

/// The user's file with `setting` set to `value` (None: back to the default).
fn user_edit(setting: &Setting, user: &mut Values, value: Option<Value>) {
    if has_os_override(user, setting.id) {
        let os_key = current_os_key();
        let desired = desired_os_override_value(setting, user, value);
        if let Some(os_map) = user.get_mut(&os_key).and_then(Value::as_object_mut) {
            match desired {
                Some(v) => {
                    os_map.insert(setting.id.to_string(), v);
                }
                None => {
                    os_map.remove(setting.id);
                }
            }
        }
        return;
    }
    match desired_user_value(setting, user, value) {
        Some(value) => user.insert(setting.id.to_string(), value),
        None => user.remove(setting.id),
    };
}

/// Surgically apply one user setting edit to `settings.jsonc` (or existing
/// `settings.json`), preserving all user comments, key order, trailing commas,
/// and indentation verbatim. Refuses to overwrite syntactically broken files.
fn persist_user_op(setting: &Setting, value: Option<Value>, generation: Option<u64>) -> Result<()> {
    let _write_guard = paths::lock_settings_write();
    let path = user_file();
    let raw_obj = match super::read_user_file()? {
        Some(Value::Object(map)) => map,
        _ => Values::new(),
    };
    let existing_text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => "{\n}\n".to_owned(),
        Err(err) => return Err(err.into()),
    };
    let updated_text = if has_os_override(&raw_obj, setting.id) {
        let os_key = current_os_key();
        let desired = desired_os_override_value(setting, &raw_obj, value);
        jsonc::set_key_in_path(&existing_text, &[os_key.as_str()], setting.id, desired.as_ref())
            .map_err(|err| anyhow::anyhow!("{} can't be edited ({err})", path.display()))?
    } else {
        let desired = desired_user_value(setting, &raw_obj, value);
        jsonc::set_top_level_key(&existing_text, setting.id, desired.as_ref())
            .map_err(|err| anyhow::anyhow!("{} can't be edited ({err})", path.display()))?
    };
    super::write_text_atomic(&path, &updated_text)?;
    if let Some(watcher) = WATCHER.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        watcher.record_internal_write(&path);
    }

    let (valid, diags, report, file_stamp) = load_and_validate_user();
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if generation.is_none_or(|op_gen| op_gen == cache.user_gen) {
        cache.user = Some(valid);
        cache.user_diagnostics = diags;
        cache.user_migration = report;
        cache.user_stamp = file_stamp;
    }
    Ok(())
}

/// Synchronous user write helper (primarily for tests verifying surgical JSONC
/// editing, sparse serialization, and error handling).
#[cfg(test)]
pub(crate) fn write_user_sync(id: &str, value: Option<Value>) -> Result<()> {
    let setting = setting(id).ok_or_else(|| anyhow::anyhow!("unknown setting {id}"))?;
    persist_user_op(setting, value, None)
}

/// Surgically write `setting` in the project at `root`'s file, preserving
/// comments and trailing commas. A syntactically broken file is never
/// overwritten.
fn persist_project_op(setting: &Setting, root: &Path, value: Option<Value>, generation: Option<u64>) -> Result<()> {
    if !has_project_settings(root) {
        anyhow::bail!("{} is on an SSH host: dove can't keep its own settings there yet", root.display());
    }
    let path = project_file(root);
    let (existing_text, parsed) = super::read_settings_file_with_text(&path)
        .map_err(|why| anyhow::anyhow!("{} can't be read ({why}): fix it, then dove changes it again", path.display()))?;
    let mut values = parsed.unwrap_or_default();
    match &value {
        Some(val) => {
            values.insert(setting.id.to_string(), val.clone());
        }
        None => {
            values.remove(setting.id);
        }
    }

    // If the file is empty and has no comments worth keeping, remove it on reset.
    let had_comments = existing_text.as_deref().is_some_and(|t| t.contains("//") || t.contains("/*"));
    if values.is_empty() && !had_comments {
        match std::fs::remove_file(&path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
    } else {
        let base_text = existing_text.unwrap_or_else(|| "{\n}\n".to_owned());
        let updated_text = jsonc::set_top_level_key(&base_text, setting.id, value.as_ref())
            .map_err(|err| anyhow::anyhow!("{} can't be edited ({err})", path.display()))?;
        super::write_text_atomic(&path, &updated_text)?;
    }

    if let Some(watcher) = WATCHER.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        watcher.record_internal_write(&path);
    }

    let source_after = std::fs::read_to_string(&path).ok();
    let (valid, diags) = diagnostics::validate_layer(&path, &values, source_after.as_deref(), |id| SCHEMA_MAP.get(id));
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.project_errors.remove(root);
    if generation.is_none_or(|op_gen| cache.project_gens.get(root).copied().unwrap_or(0) == op_gen) {
        cache.projects.insert(root.to_path_buf(), valid);
        cache.project_stamps.insert(root.to_path_buf(), stamp(&path));
        if diags.is_empty() {
            cache.project_diagnostics.remove(root);
        } else {
            cache.project_diagnostics.insert(root.to_path_buf(), diags);
        }
    }
    Ok(())
}

/// Forget the user file's cached copy (it was written or needs re-reading).
#[cfg(test)]
pub(super) fn forget_user() {
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).user = None;
}

/// Why the project at `root`'s settings file can't be read (None: it can,
/// or there is none). Until it's fixed, dove changes nothing in it.
pub fn project_error(root: &Path) -> Option<String> {
    with_project(root, |_, _| ());
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).project_errors.get(root).cloned()
}

fn changed(cx: &mut App) {
    let revision = cx.try_global::<Changed>().map_or(0, |changed| changed.revision) + 1;
    cx.set_global(Changed { revision });
    cx.refresh_windows();
}

/// Read every settings file again (a file changed or was migrated).
pub fn reload(cx: &mut App) {
    flush();
    {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.user = None;
        cache.projects.clear();
        cache.project_stamps.clear();
        cache.project_errors.clear();
        cache.project_diagnostics.clear();
    }
    changed(cx);
    for setting in registry::all() {
        if let Some(run) = setting.on_change {
            run(cx);
        }
    }
}

/// Whether the project at `root`'s settings file was written since dove
/// read it (or wrote it itself).
#[cfg(test)]
fn project_moved(root: &Path, was: &Stamp) -> bool {
    has_project_settings(root) && stamp(&project_file(root)) != *was
}

/// A file was saved in dove's editor: settings that live in it apply.
pub fn file_saved(path: &Path, cx: &mut App) {
    let is_settings = path.file_name().is_some_and(paths::is_settings_filename)
        && (same_file(path, &user_file()) || path.parent().and_then(Path::file_name).is_some_and(|dir| dir == ".dove"));
    if is_settings {
        reload(cx);
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (canonical(a), canonical(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    }
}

fn canonical(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// What a row of the page needs: the setting, where it is edited, its
/// effective value, and the provenance layer that supplied it.
pub struct RowCx {
    pub setting: &'static Setting,
    pub scope: Scope,
    /// The project the page shows (its markers, its values).
    pub root: Option<PathBuf>,
    /// The value that shows in [`Self::scope`].
    pub value: Value,
    pub changed: bool,
    /// Winning provenance layer for this setting (`Default`, `User`, `Profile`,
    /// `Os`, `Project`, `Language`, `CliOverlay`).
    pub provenance: LayerScope,
    /// Drawn among search results: the description says the section too.
    pub in_search: bool,
}

impl RowCx {
    pub fn new(setting: &'static Setting, scope: Scope, root: Option<PathBuf>) -> Self {
        let value = shown(setting.id, &scope);
        let changed = is_changed(setting, &scope);
        let provenance = resolve_with_provenance(setting.id, scope.root(), None).source;
        Self { setting, scope, root, value, changed, provenance, in_search: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::registry::{Control, Def, Page};
    use serde_json::json;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    const TAB: Setting = Setting::new("editor.tab_size", Page::Editor, "Typing", "Tab size", Def::Int(4), Control::Toggle).project();
    const USER_ONLY: Setting = Setting::new("files.auto_save", Page::General, "Files", "Save", Def::Bool(true), Control::Toggle);
    const OLD: Setting =
        Setting::new("appearance.smooth_caret", Page::Appearance, "", "", Def::Bool(true), Control::Toggle).legacy("/smooth_caret");

    fn obj(value: Value) -> Values {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn the_project_wins_then_the_user_then_the_default() {
        let user = obj(json!({"editor.tab_size": 2}));
        let project = obj(json!({"editor.tab_size": 8}));
        assert_eq!(resolve(&TAB, &user, Some(&project)), json!(8));
        assert_eq!(resolve(&TAB, &user, None), json!(2));
        assert_eq!(resolve(&TAB, &Values::new(), Some(&Values::new())), json!(4));
    }

    #[test]
    fn a_project_cannot_set_what_only_the_user_may() {
        let project = obj(json!({"files.auto_save": false}));
        assert_eq!(resolve(&USER_ONLY, &Values::new(), Some(&project)), json!(true));
    }

    #[test]
    fn an_older_field_counts_until_the_dotted_key_exists() {
        let mut user = obj(json!({"smooth_caret": false}));
        assert_eq!(resolve(&OLD, &user, None), json!(false));
        user_edit(&OLD, &mut user, Some(json!(true)));
        // Back to the default, written so the older field no longer counts.
        assert_eq!(user.get("appearance.smooth_caret"), Some(&json!(true)));
        assert_eq!(resolve(&OLD, &user, None), json!(true));
    }

    #[test]
    fn setting_the_default_drops_the_key_and_reset_does_too() {
        let mut user = obj(json!({"editor.tab_size": 2, "theme": "dark"}));
        user_edit(&TAB, &mut user, Some(json!(4)));
        assert_eq!(user, obj(json!({"theme": "dark"})));
        user_edit(&TAB, &mut user, Some(json!(3)));
        user_edit(&TAB, &mut user, None);
        assert_eq!(user, obj(json!({"theme": "dark"})));
    }

    #[test]
    fn a_null_value_means_unset() {
        let user = obj(json!({"editor.tab_size": null}));
        assert_eq!(resolve(&TAB, &user, None), json!(4));
    }

    #[test]
    fn a_project_list_that_adds_keeps_the_users_items_first() {
        const ALLOWED: Setting =
            Setting::new("agents.allowed", Page::Agents, "", "", Def::Strs(&["cargo check"]), Control::Chips { add: "" }).project().adds();
        let user = obj(json!({"agents.allowed": ["cargo check", "cargo test"]}));
        let project = obj(json!({"agents.allowed": ["cargo test", "npm run lint"]}));
        assert_eq!(resolve(&ALLOWED, &user, Some(&project)), json!(["cargo check", "cargo test", "npm run lint"]));
        assert_eq!(resolve(&ALLOWED, &Values::new(), Some(&project)), json!(["cargo check", "cargo test", "npm run lint"]));
        // Without `adds`, the project's list replaces the user's.
        let replaced = Setting { adds: false, ..ALLOWED };
        assert_eq!(resolve(&replaced, &user, Some(&project)), json!(["cargo test", "npm run lint"]));
    }

    /// A settings.json as dove wrote it before the Settings page: its typed
    /// fields only, none of them at the default.
    const OLD_PROFILE: &str = r#"{
        "theme": "Light",
        "last_folder": "C:\\code\\shop",
        "pace": "Calm",
        "lean_look": false,
        "nest_enabled": false,
        "nest_opens_as": "Toggle",
        "smooth_caret": false,
        "smooth_scroll": false,
        "typing_animation": false,
        "recent_models": ["anthropic/claude-sonnet-4-5"],
        "open_problems_on_failure": false,
        "format_on_save": true,
        "resume_interrupted_agents": true,
        "first_run_done": true,
        "keymap": "VsCode",
        "desktop_dock": {"show": "Always", "snap": false, "on_top": false},
        "projects": {"open": ["C:\\code\\shop", "C:\\code\\api"], "active": "C:\\code\\api", "seeded": true},
        "changes_split": true,
        "changes_tree_width": 300.0,
        "language_servers": {"python": {"enabled": false, "dont_ask": true}},
        "live_share": {"name": "Ada", "network": "Local"},
        "code_layout": {"sidebar": false, "bottom_panel": true, "agents_panel": false, "status_bar": true, "bottom_right": true},
        "terminal_shell": {"program": "C:\\Program Files\\PowerShell\\7\\pwsh.exe", "args": ["-NoLogo"]},
        "material": "Glass"
    }"#;

    #[test]
    fn an_older_doves_settings_show_on_the_pages_and_survive_a_change_there() {
        let old: Value = serde_json::from_str(OLD_PROFILE).unwrap();
        let user = obj(old.clone());
        let mut taken_over = 0;
        for setting in registry::all() {
            let Some(was) = setting.legacy.and_then(|pointer| old.pointer(pointer)) else { continue };
            taken_over += 1;
            let shown = resolve(setting, &user, None);
            assert_eq!(&shown, was, "{} lost {}", setting.id, setting.legacy.unwrap_or_default());
            if let Control::Select(choices) | Control::Segmented(choices) = setting.control {
                assert!(choices.iter().any(|choice| choice.value.matches(&shown)), "{} offers no {shown}", setting.id);
            }
        }
        assert!(taken_over >= 14, "only {taken_over} settings read an older field");

        let mut edited = user.clone();
        let caret = registry::find("appearance.smooth_caret").unwrap();
        user_edit(caret, &mut edited, Some(json!(true)));
        assert_eq!(edited.len(), user.len() + 1, "only the edited key is added");
        for (key, was) in &user {
            assert_eq!(edited.get(key), Some(was), "lost {key}");
        }
        assert_eq!(edited.get("appearance.smooth_caret"), Some(&json!(true)));
        assert_eq!(resolve(caret, &edited, None), json!(true));
    }

    #[test]
    fn saving_one_setting_keeps_settings_json_sparse_with_no_defaults() {
        let mut user = Values::new();
        let tab = registry::find("editor.tab_size").unwrap();
        user_edit(tab, &mut user, Some(json!(2)));
        assert_eq!(Value::Object(user), json!({"editor.tab_size": 2}));
    }

    #[test]
    fn project_jsonc_preserves_comments_and_broken_syntax_is_never_overwritten() {
        let root = std::env::temp_dir().join(format!("dove-project-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".dove")).unwrap();
        let file = project_file(&root);
        let forget = |root: &Path| {
            let mut cache = CACHE.lock().unwrap();
            cache.projects.remove(root);
            cache.project_errors.remove(root);
            cache.project_diagnostics.remove(root);
        };
        // Comments and trailing commas are valid JSONC and preserved on edit!
        let jsonc_src = "// Team settings\n{\n  // Keep 2 spaces\n  \"editor.tab_size\": 2,\n  \"files.hide\": [\"dist\",],\n}\n";
        std::fs::write(&file, jsonc_src).unwrap();
        forget(&root);
        assert_eq!(project_error(&root), None);
        assert_eq!(with_project(&root, |values, _| values.clone()), obj(json!({"editor.tab_size": 2, "files.hide": ["dist"]})));
        persist_project_op(&TAB, &root, Some(json!(8)), None).unwrap();
        let after = std::fs::read_to_string(&file).unwrap();
        assert!(after.contains("// Team settings"), "top comment preserved:\n{after}");
        assert!(after.contains("// Keep 2 spaces"), "inline comment preserved:\n{after}");
        let parsed = jsonc::parse_object(&after).unwrap().unwrap();
        assert_eq!(parsed["editor.tab_size"], json!(8));
        assert_eq!(parsed["files.hide"], json!(["dist"]));

        // Actual syntax error: never overwritten, error reported.
        let broken = "{\n  \"editor.tab_size\": 2\n";
        std::fs::write(&file, broken).unwrap();
        forget(&root);
        assert!(project_error(&root).is_some());
        assert!(persist_project_op(&TAB, &root, Some(json!(4)), None).is_err());
        assert!(persist_project_op(&TAB, &root, None, None).is_err(), "a reset doesn't delete it");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);

        // Invalid single field: reports a diagnostic while valid fields still apply!
        let partial = "{\n  \"editor.tab_size\": 999,\n  \"editor.format_on_save\": true\n}\n";
        std::fs::write(&file, partial).unwrap();
        forget(&root);
        assert_eq!(project_error(&root), None);
        let diags = project_diagnostics(&root);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].key.as_deref(), Some("editor.tab_size"));
        assert_eq!(value("editor.format_on_save", Some(&root)), json!(true));
        assert_eq!(value("editor.tab_size", Some(&root)), json!(4), "invalid field falls back to default");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_project_on_an_ssh_host_has_no_settings_file_here() {
        let root = Path::new("dove-ssh:box/home/me/proj");
        assert!(!has_project_settings(root));
        assert!(has_project_settings(&std::env::temp_dir()));
        assert!(persist_project_op(&TAB, root, Some(json!(2)), None).is_err());
        assert!(!Path::new("dove-ssh:box").exists(), "no folder made where dove runs");
        assert_eq!(with_project(root, |values, _| values.clone()), Values::new());
        assert_eq!(project_error(root), None);
    }

    #[test]
    fn a_settings_file_written_outside_dove_is_noticed_and_doves_own_write_is_not() {
        let root = std::env::temp_dir().join(format!("dove-project-settings-moved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".dove")).unwrap();
        let file = project_file(&root);
        std::fs::write(&file, "{\"editor.tab_size\": 2}").unwrap();
        let moved = || {
            let cache = CACHE.lock().unwrap();
            project_moved(&root, cache.project_stamps.get(&root).unwrap())
        };
        assert_eq!(with_project(&root, |values, _| values.clone()), obj(json!({"editor.tab_size": 2})));
        assert!(!moved(), "just read");
        persist_project_op(&TAB, &root, Some(json!(8)), None).unwrap();
        assert!(!moved(), "dove wrote it itself");
        std::fs::write(&file, "{\"editor.tab_size\": 16}").unwrap();
        assert!(moved(), "written outside dove");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_generation_persist_does_not_clobber_newer_project_cache() {
        let root = std::env::temp_dir().join(format!("dove-project-gen-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".dove")).unwrap();
        let file = project_file(&root);
        std::fs::write(&file, "{}").unwrap();

        with_project(&root, |_, _| ());
        {
            let mut cache = CACHE.lock().unwrap();
            cache.project_gens.insert(root.clone(), 2);
            cache.projects.insert(root.clone(), obj(json!({"editor.tab_size": 8})));
        }
        // Older op (gen 1) finishes after gen 2 updated in-memory cache.
        persist_project_op(&TAB, &root, Some(json!(2)), Some(1)).unwrap();
        let cached = with_project(&root, |values, _| values.clone());
        assert_eq!(cached.get("editor.tab_size"), Some(&json!(8)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn every_legacy_migration_target_exists_in_registry() {
        for (_, canonical) in migrations::LEGACY_MAPPINGS {
            assert!(registry::find(canonical).is_some(), "migration target {canonical} missing from registry");
        }
        assert!(registry::find("desktop_dock.settings").is_some());
        assert!(registry::find("notify.carried_over").is_some());
    }

    #[test]
    fn user_edit_updates_and_removes_active_os_override() {
        let os_key = current_os_key();
        let mut user = obj(json!({ os_key.clone(): { "editor.tab_size": 2 } }));
        assert_eq!(resolve(&TAB, &user, None), json!(2));

        user_edit(&TAB, &mut user, Some(json!(8)));
        assert_eq!(resolve(&TAB, &user, None), json!(8));
        assert_eq!(user[&os_key]["editor.tab_size"], json!(8));

        user_edit(&TAB, &mut user, None);
        assert_eq!(resolve(&TAB, &user, None), json!(4));
        assert!(user[&os_key].get("editor.tab_size").is_none());
    }

    #[test]
    fn effort_schema_accepts_all_agent_effort_levels() {
        let effort = SCHEMA_MAP.get("ai.effort").expect("ai.effort schema");
        for id in ["ai.effort", "ai.lead_effort"] {
            let setting = registry::find(id).unwrap();
            let (Control::Select(choices) | Control::Segmented(choices)) = setting.control else { panic!("{id} is a choice") };
            for level in ["low", "medium", "high", "xhigh", "max"] {
                assert!(choices.iter().any(|choice| choice.value.matches(&json!(level))), "{id} can be set to {level} in Settings");
            }
        }
        for valid in ["off", "auto", "low", "medium", "high", "xhigh", "max"] {
            assert!(diagnostics::validate_value(effort, &json!(valid)).is_ok(), "ai.effort should accept {valid}");
        }
        let lead = SCHEMA_MAP.get("ai.lead_effort").expect("ai.lead_effort schema");
        for valid in ["off", "low", "medium", "high", "xhigh", "max"] {
            assert!(diagnostics::validate_value(lead, &json!(valid)).is_ok(), "ai.lead_effort should accept {valid}");
        }
    }
}
