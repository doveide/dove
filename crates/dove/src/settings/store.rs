//! The registry's values, layered: the user's `settings.json` (flat dotted
//! ids next to the older typed fields of [`Settings`]) and each project's
//! `.dove/settings.json` (the same ids, committed with the project). A
//! project's value wins for the settings that allow it; then the user's;
//! then the registry's default.
//!
//! Reads ([`get`], [`value`]) come from a cache that needs no `cx`; writes
//! ([`set`]) go to the file, then bump [`Changed`] so whoever observes it
//! redraws, and run the setting's `on_change`. The cache reloads when one of
//! these files is saved in dove's editor ([`file_saved`]), on [`reload`], and
//! while the Settings page shows, when one was written outside dove
//! ([`reload_if_moved`]).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::SystemTime,
};

use anyhow::Result;
use gpui_kit::{App, Global};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::{
    Settings,
    registry::{self, Setting},
};

type Values = Map<String, Value>;

/// Where a change goes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The user's settings: every project.
    User,
    /// This project's `.dove/settings.json`.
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

/// A settings file's modified time and length when dove read it (None:
/// there was none), to tell a write from outside dove since.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

#[derive(Default)]
struct Cache {
    /// The whole user settings.json, once read.
    user: Option<Values>,
    /// The user file's stamp when [`Self::user`] was read.
    user_stamp: Stamp,
    /// Each project's `.dove/settings.json` (empty when it has none, or
    /// when it can't be read).
    projects: HashMap<PathBuf, Values>,
    /// Each project file's stamp when it was read or written.
    project_stamps: HashMap<PathBuf, Stamp>,
    /// Why a project's file can't be read, while it can't.
    project_errors: HashMap<PathBuf, String>,
    /// What the user file and each project file held when dove first read
    /// them: a setting that needs a restart has taken effect only if its
    /// value is still that.
    launch_user: Option<Values>,
    launch_projects: HashMap<PathBuf, Values>,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

/// A settings file's keys (none when there is no file); why not when it
/// can't be read or isn't a JSON object.
fn read_object(path: &Path) -> Result<Values, String> {
    match super::read_settings_file(path)? {
        Some(Value::Object(values)) => Ok(values),
        _ => Ok(Values::new()),
    }
}

/// A project's settings file.
pub fn project_file(root: &Path) -> PathBuf {
    root.join(".dove").join("settings.json")
}

/// Whether dove reads and writes the own settings of the project at
/// `root`: not for a project on an SSH host, whose file is on the host
/// (`dove-ssh:<alias>/…` resolves nowhere here) and can't be kept there yet.
pub fn has_project_settings(root: &Path) -> bool {
    !crate::remote::fs::is_ssh_path(root)
}

/// The user's settings file.
pub fn user_file() -> PathBuf {
    super::settings_path()
}

fn with_user<R>(f: impl FnOnce(&Values, &Values) -> R) -> R {
    let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.user.is_none() {
        // Taken before the read: a write in between shows as moved.
        cache.user_stamp = stamp(&user_file());
        let read = super::user_values();
        cache.launch_user.get_or_insert_with(|| read.clone());
        cache.user = Some(read);
    }
    let Cache { user: Some(user), launch_user: Some(launch), .. } = &*cache else { unreachable!("both are set above") };
    f(user, launch)
}

fn with_project<R>(root: &Path, f: impl FnOnce(&Values, &Values) -> R) -> R {
    let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let cache = &mut *cache;
    let errors = &mut cache.project_errors;
    let stamps = &mut cache.project_stamps;
    let values = cache.projects.entry(root.to_path_buf()).or_insert_with(|| {
        let read = if has_project_settings(root) {
            stamps.insert(root.to_path_buf(), stamp(&project_file(root)));
            read_object(&project_file(root))
        } else {
            Ok(Values::new())
        };
        read.unwrap_or_else(|why| {
            errors.insert(root.to_path_buf(), why);
            Values::new()
        })
    });
    let launch = cache.launch_projects.entry(root.to_path_buf()).or_insert_with(|| values.clone());
    f(values, launch)
}

/// The user's own value of `setting`: its dotted key, else where an older
/// dove kept it. None: the default applies.
fn user_of(setting: &Setting, user: &Values) -> Option<Value> {
    user.get(setting.id)
        .cloned()
        .or_else(|| setting.legacy.and_then(|pointer| Value::Object(user.clone()).pointer(pointer).cloned()))
        .filter(|value| !value.is_null())
}

/// The project's own value of `setting`, when the setting allows one.
fn project_of(setting: &Setting, project: &Values) -> Option<Value> {
    setting.project.then(|| project.get(setting.id).cloned()).flatten().filter(|value| !value.is_null())
}

/// The value that applies: the project's (when allowed and given), the
/// user's, or the default.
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

fn setting(id: &str) -> Option<&'static Setting> {
    let found = registry::find(id);
    debug_assert!(found.is_some(), "no setting {id} in the registry");
    found
}

/// The value of `id` that applies in the project at `root` (or for every
/// project with None).
pub fn value(id: &str, root: Option<&Path>) -> Value {
    let Some(setting) = setting(id) else {
        return Value::Null;
    };
    let project = root.filter(|_| setting.project).map(|root| with_project(root, |values, _| values.clone()));
    with_user(|user, _| resolve(setting, user, project.as_ref()))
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
    use registry::Control;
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
/// to the default, a project's to the user's). Then everyone following
/// [`Changed`] hears of it and the setting's `on_change` runs.
pub fn set(id: &str, scope: &Scope, value: Option<Value>, cx: &mut App) {
    let Some(setting) = setting(id) else {
        return;
    };
    let written = match scope {
        Scope::User => write_user(setting, value),
        Scope::Project(root) => write_project(setting, root, value),
    };
    if let Err(err) = written {
        log::warn!("could not save setting {id}: {err:#}");
    }
    changed(cx);
    if let Some(run) = setting.on_change {
        run(cx);
    }
}

/// The user's file with `setting` set to `value` (None: back to the
/// default). Setting the default drops the key, unless an older dove's
/// field still holds another value: then the default is written so it wins.
fn user_edit(setting: &Setting, user: &mut Values, value: Option<Value>) {
    let default = setting.default.value();
    let legacy = setting
        .legacy
        .and_then(|pointer| Value::Object(user.clone()).pointer(pointer).cloned())
        .filter(|old| !old.is_null() && *old != default);
    match value.filter(|value| *value != default).or(legacy.map(|_| default)) {
        Some(value) => user.insert(setting.id.to_string(), value),
        None => user.remove(setting.id),
    };
}

fn write_user(setting: &Setting, value: Option<Value>) -> Result<()> {
    let mut user = super::user_values();
    user_edit(setting, &mut user, value);
    with_user_values(Settings::load(), user).save()
}

/// `settings` with the dotted keys of `user` (the edited file): every
/// other key, typed or not, stays as it was.
fn with_user_values(mut settings: Settings, user: Values) -> Settings {
    settings.values.retain(|key, _| !key.contains('.'));
    settings.values.extend(user.into_iter().filter(|(key, _)| key.contains('.')));
    settings
}

/// Write `setting` in the project at `root`'s file. A file that can't be
/// read (a typo, a comment) is left as it is: writing would drop the rest.
fn write_project(setting: &Setting, root: &Path, value: Option<Value>) -> Result<()> {
    if !has_project_settings(root) {
        anyhow::bail!("{} is on an SSH host: dove can't keep its own settings there yet", root.display());
    }
    let path = project_file(root);
    let mut values = read_object(&path)
        .map_err(|why| anyhow::anyhow!("{} can't be read ({why}): fix it, then dove changes it again", path.display()))?;
    match value {
        Some(value) => values.insert(setting.id.to_string(), value),
        None => values.remove(setting.id),
    };
    if values.is_empty() {
        match std::fs::remove_file(&path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
    } else {
        super::write_json(&path, &Value::Object(values.clone()))?;
    }
    let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.projects.insert(root.to_path_buf(), values);
    cache.project_stamps.insert(root.to_path_buf(), stamp(&path));
    cache.project_errors.remove(root);
    Ok(())
}

/// Forget the user file's cached copy (it was written).
pub(super) fn forget_user() {
    CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).user = None;
}

/// Why the project at `root`'s settings file can't be read (None: it can,
/// or there is none). Until it's fixed, dove changes nothing in it.
pub fn project_error(root: &Path) -> Option<String> {
    with_project(root, |_, _| ());
    CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).project_errors.get(root).cloned()
}

fn changed(cx: &mut App) {
    let revision = cx.try_global::<Changed>().map_or(0, |changed| changed.revision) + 1;
    cx.set_global(Changed { revision });
    cx.refresh_windows();
}

/// Read every settings file again (the page opened; a file changed).
pub fn reload(cx: &mut App) {
    {
        let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.user = None;
        cache.projects.clear();
        cache.project_stamps.clear();
        cache.project_errors.clear();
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
fn project_moved(root: &Path, was: &Stamp) -> bool {
    has_project_settings(root) && stamp(&project_file(root)) != *was
}

/// Read every settings file again when one dove read was written outside
/// it since (another editor, a script, a pull): what is shown follows.
pub fn reload_if_moved(cx: &mut App) {
    let moved = {
        let cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        (cache.user.is_some() && stamp(&user_file()) != cache.user_stamp)
            || cache.project_stamps.iter().any(|(root, was)| project_moved(root, was))
    };
    if moved {
        reload(cx);
    }
}

/// A file was saved in dove's editor: settings that live in it apply.
pub fn file_saved(path: &Path, cx: &mut App) {
    let is_settings = path.file_name().is_some_and(|name| name == "settings.json")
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

/// What a row of the page needs: the setting, where it is edited and its
/// value there.
pub struct RowCx {
    pub setting: &'static Setting,
    pub scope: Scope,
    /// The project the page shows (its markers, its values).
    pub root: Option<PathBuf>,
    /// The value that shows in [`Self::scope`].
    pub value: Value,
    pub changed: bool,
    /// Drawn among search results: the description says the section too.
    pub in_search: bool,
}

impl RowCx {
    pub fn new(setting: &'static Setting, scope: Scope, root: Option<PathBuf>) -> Self {
        let value = shown(setting.id, &scope);
        let changed = is_changed(setting, &scope);
        Self { setting, scope, root, value, changed, in_search: false }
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

    /// Whether `had`'s every key (deep) is in `has` with the same value: a
    /// typed field may write its defaults beside what the file had.
    fn kept(had: &Value, has: &Value) -> bool {
        match (had, has) {
            (Value::Object(had), Value::Object(has)) => had.iter().all(|(key, was)| has.get(key).is_some_and(|now| kept(was, now))),
            (Value::Number(had), Value::Number(has)) => had.as_f64() == has.as_f64(),
            _ => had == has,
        }
    }

    #[test]
    fn an_older_doves_settings_show_on_the_pages_and_survive_a_change_there() {
        let old: Value = serde_json::from_str(OLD_PROFILE).unwrap();
        let user = obj(old.clone());
        // Every setting that took over an older field shows that field's
        // value, one its control offers.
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

        // A change on a page adds its dotted key; the file keeps every
        // field it had, also one no dove reads any more.
        let mut edited = user.clone();
        let caret = registry::find("appearance.smooth_caret").unwrap();
        user_edit(caret, &mut edited, Some(json!(true)));
        let saved = serde_json::to_value(with_user_values(Settings::from_json(old.clone()), edited)).unwrap();
        assert!(kept(&old, &saved), "the file lost or rewrote a field:\n{saved:#}");
        assert_eq!(saved["appearance.smooth_caret"], json!(true));
        assert_eq!(resolve(caret, &obj(saved.clone()), None), json!(true));

        // Saved again (a typed field changed elsewhere), the page's value stays.
        let again = serde_json::to_value(Settings::from_json(saved.clone())).unwrap();
        assert_eq!(again, saved);
        // An older dove still reads its own fields from it.
        let older: Settings = serde_json::from_value(saved).unwrap();
        assert_eq!((older.theme.as_deref(), older.pace, older.smooth_caret), (Some("Light"), crate::motion::Pace::Calm, false));
        assert_eq!(older.terminal_shell.map(|shell| shell.args), Some(vec!["-NoLogo".to_owned()]));
    }

    #[test]
    fn a_project_file_that_doesnt_parse_is_never_written_over() {
        let root = std::env::temp_dir().join(format!("dove-project-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".dove")).unwrap();
        let file = project_file(&root);
        let forget = |root: &Path| {
            let mut cache = CACHE.lock().unwrap();
            cache.projects.remove(root);
            cache.project_errors.remove(root);
        };
        // A trailing comma, a comment: the file stays as it is, and why is said.
        for broken in ["{\"editor.tab_size\": 2,}", "// ours\n{\"editor.tab_size\": 2}"] {
            std::fs::write(&file, broken).unwrap();
            forget(&root);
            assert!(project_error(&root).is_some(), "{broken}");
            assert!(write_project(&TAB, &root, Some(json!(8))).is_err(), "{broken}");
            assert!(write_project(&TAB, &root, None).is_err(), "a reset doesn't delete it");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
        }
        // Saved with a byte order mark (PowerShell 5.1): read, and a change keeps the rest.
        std::fs::write(&file, "\u{feff}{\"editor.tab_size\": 2, \"files.hide\": [\"dist\"]}").unwrap();
        forget(&root);
        assert_eq!(project_error(&root), None);
        assert_eq!(with_project(&root, |values, _| values.clone()), obj(json!({"editor.tab_size": 2, "files.hide": ["dist"]})));
        write_project(&TAB, &root, Some(json!(8))).unwrap();
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written, json!({"editor.tab_size": 8, "files.hide": ["dist"]}));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_project_on_an_ssh_host_has_no_settings_file_here() {
        let root = Path::new("dove-ssh:box/home/me/proj");
        assert!(!has_project_settings(root));
        assert!(has_project_settings(&std::env::temp_dir()));
        assert!(write_project(&TAB, root, Some(json!(2))).is_err());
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
        write_project(&TAB, &root, Some(json!(8))).unwrap();
        assert!(!moved(), "dove wrote it itself");
        // Another editor, a script: a different length is a different stamp
        // whatever the clock's resolution.
        std::fs::write(&file, "{\"editor.tab_size\": 16}").unwrap();
        assert!(moved(), "written outside dove");
        let _ = std::fs::remove_dir_all(&root);
    }
}
