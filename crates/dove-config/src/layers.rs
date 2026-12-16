//! Typed layered merge with OS overrides, trust-gated project overrides,
//! per-language `[lang]` overrides, explicit merge combinators, and full
//! per-key provenance tracking.
//!
//! Resolution precedence (lowest -> highest):
//! 1. `Default`
//! 2. `Global` (optional machine/system layer)
//! 3. `User` (`~/.config/dove/settings.jsonc`)
//! 4. `Profile` (when `--profile <name>` is active)
//! 5. `Os` (`os.macos` / `os.windows` / `os.linux` inside User/Profile/Global)
//! 6. `Project` (`<root>/.dove/settings.jsonc`, trust-gated for sensitive keys)
//! 7. `Language` (`"[rust]": { ... }` from User/Profile/Project)
//! 8. `CliOverlay` (repeatable `--config <file>`, never persisted to disk)

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::schema::{MergeStrategy, SchemaEntry};

/// Identifies which configuration layer supplied a setting's effective value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayerScope {
    Default,
    Global(PathBuf),
    User(PathBuf),
    Profile { name: String, path: PathBuf },
    Os { os: String, path: PathBuf },
    Project(PathBuf),
    Language { language: String, path: PathBuf },
    CliOverlay(PathBuf),
}

impl LayerScope {
    /// Short human-readable badge label for UI override indicators and CLI output.
    pub fn badge(&self) -> String {
        match self {
            LayerScope::Default => "Default".to_owned(),
            LayerScope::Global(_) => "Global".to_owned(),
            LayerScope::User(_) => "User".to_owned(),
            LayerScope::Profile { name, .. } => format!("Profile: {name}"),
            LayerScope::Os { os, .. } => format!("OS: {os}"),
            LayerScope::Project(_) => "Project".to_owned(),
            LayerScope::Language { language, .. } => format!("[{language}]"),
            LayerScope::CliOverlay(_) => "CLI --config".to_owned(),
        }
    }

    /// The file path that provided this value, if any.
    pub fn path(&self) -> Option<&Path> {
        match self {
            LayerScope::Default => None,
            LayerScope::Global(p)
            | LayerScope::User(p)
            | LayerScope::Profile { path: p, .. }
            | LayerScope::Os { path: p, .. }
            | LayerScope::Project(p)
            | LayerScope::Language { path: p, .. }
            | LayerScope::CliOverlay(p) => Some(p),
        }
    }
}

/// A resolved setting value together with its winning provenance and any
/// lower-priority values that were overridden.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedValue {
    pub value: Value,
    pub source: LayerScope,
    pub overridden: Vec<(LayerScope, Value)>,
}

/// One loaded configuration layer (already parsed, migrated in memory, and
/// validated per-field).
#[derive(Clone, Debug)]
pub struct ConfigLayer {
    pub scope: LayerScope,
    pub values: Map<String, Value>,
    /// True for project layers where sensitive keys require explicit project trust.
    pub is_project: bool,
}

/// Runtime context used when resolving a key across layers.
#[derive(Clone, Debug)]
pub struct ResolveContext<'a> {
    pub project_trusted: bool,
    pub language: Option<&'a str>,
    pub os: &'a str,
}

impl Default for ResolveContext<'_> {
    fn default() -> Self {
        Self { project_trusted: true, language: None, os: current_os() }
    }
}

/// Canonical OS identifier used for `os.<name>` override blocks.
pub const fn current_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

/// Apply `strategy` to combine a lower-priority `base` value with a
/// higher-priority `override_val`.
pub fn merge_values(strategy: MergeStrategy, base: Value, override_val: Value) -> Value {
    match strategy {
        MergeStrategy::Replace => override_val,
        MergeStrategy::SaturatingBool => match (base.as_bool(), override_val.as_bool()) {
            (Some(a), Some(b)) => Value::Bool(a || b),
            _ => override_val,
        },
        MergeStrategy::ExtendingVec => match (base, override_val) {
            (Value::Array(mut items), Value::Array(added)) => {
                for item in added {
                    if !items.contains(&item) {
                        items.push(item);
                    }
                }
                Value::Array(items)
            }
            (_, other) => other,
        },
    }
}

/// Resolve `entry` across `layers` (ordered lowest-priority to highest-priority)
/// using `ctx`, returning both the effective value and full provenance.
///
/// Precedence passes:
/// 1. Non-project base layers (`Global` -> `User` -> `Profile`) direct keys
/// 2. `os.<os>` override blocks from non-project base layers
/// 3. `Project` direct keys (when allowed and trusted)
/// 4. `[language]` override blocks across base layers (`Global` -> `User` -> `Profile` -> `Project`)
/// 5. `CliOverlay` layers (direct, `os.<os>`, and `[language]` blocks in CLI order)
pub fn resolve_key(entry: &SchemaEntry, layers: &[ConfigLayer], ctx: &ResolveContext<'_>) -> ResolvedValue {
    let mut current_value = entry.default.clone();
    let mut current_source = LayerScope::Default;
    let mut overridden = Vec::new();
    let mut had_explicit = false;

    let os_block_key = format!("os.{}", ctx.os);
    let lang_block_key = ctx.language.map(|lang| format!("[{lang}]"));

    let eligible: Vec<&ConfigLayer> = layers
        .iter()
        .filter(|layer| !(layer.is_project && (!entry.project_allowed || (entry.trust_gated && !ctx.project_trusted))))
        .collect();
    let (cli_layers, base_layers): (Vec<&ConfigLayer>, Vec<&ConfigLayer>) =
        eligible.into_iter().partition(|layer| matches!(layer.scope, LayerScope::CliOverlay(_)));

    let direct_of = |layer: &ConfigLayer| {
        layer
            .values
            .get(&entry.id)
            .cloned()
            .or_else(|| entry.legacy.as_deref().and_then(|ptr| Value::Object(layer.values.clone()).pointer(ptr).cloned()))
            .filter(|v| !v.is_null())
    };
    let block_of = |layer: &ConfigLayer, block_key: &str| {
        layer.values.get(block_key).and_then(Value::as_object).and_then(|m| m.get(&entry.id)).filter(|v| !v.is_null()).cloned()
    };

    // Pass 1: Global / User / Profile direct keys.
    for layer in base_layers.iter().copied().filter(|l| !l.is_project) {
        if let Some(val) = direct_of(layer) {
            apply_layer_value(
                entry.merge,
                &mut current_value,
                &mut current_source,
                &mut overridden,
                &mut had_explicit,
                layer.scope.clone(),
                false,
                val,
            );
        }
    }

    // Pass 2: OS override blocks (`os.<os>`) from Global / User / Profile.
    for layer in base_layers.iter().copied().filter(|l| !l.is_project) {
        if let Some(val) = block_of(layer, &os_block_key) {
            let scope = LayerScope::Os { os: ctx.os.to_owned(), path: layer.scope.path().map(Path::to_path_buf).unwrap_or_default() };
            apply_layer_value(entry.merge, &mut current_value, &mut current_source, &mut overridden, &mut had_explicit, scope, false, val);
        }
    }

    // Pass 3: Project direct keys.
    for layer in base_layers.iter().copied().filter(|l| l.is_project) {
        if let Some(val) = direct_of(layer) {
            apply_layer_value(
                entry.merge,
                &mut current_value,
                &mut current_source,
                &mut overridden,
                &mut had_explicit,
                layer.scope.clone(),
                true,
                val,
            );
        }
    }

    // Pass 4: Language override blocks (`[lang]`) across base layers.
    if let Some(lang_key) = &lang_block_key {
        for layer in &base_layers {
            if let Some(val) = block_of(layer, lang_key) {
                let scope = LayerScope::Language {
                    language: ctx.language.unwrap_or_default().to_owned(),
                    path: layer.scope.path().map(Path::to_path_buf).unwrap_or_default(),
                };
                apply_layer_value(
                    entry.merge,
                    &mut current_value,
                    &mut current_source,
                    &mut overridden,
                    &mut had_explicit,
                    scope,
                    layer.is_project,
                    val,
                );
            }
        }
    }

    // Pass 5: CLI overlays (highest priority; evaluated in CLI flag order).
    for layer in &cli_layers {
        if let Some(val) = direct_of(layer) {
            apply_layer_value(
                entry.merge,
                &mut current_value,
                &mut current_source,
                &mut overridden,
                &mut had_explicit,
                layer.scope.clone(),
                false,
                val,
            );
        }
        if let Some(val) = block_of(layer, &os_block_key) {
            let scope = LayerScope::Os { os: ctx.os.to_owned(), path: layer.scope.path().map(Path::to_path_buf).unwrap_or_default() };
            apply_layer_value(entry.merge, &mut current_value, &mut current_source, &mut overridden, &mut had_explicit, scope, false, val);
        }
        if let Some(lang_key) = &lang_block_key
            && let Some(val) = block_of(layer, lang_key)
        {
            let scope = LayerScope::Language {
                language: ctx.language.unwrap_or_default().to_owned(),
                path: layer.scope.path().map(Path::to_path_buf).unwrap_or_default(),
            };
            apply_layer_value(entry.merge, &mut current_value, &mut current_source, &mut overridden, &mut had_explicit, scope, false, val);
        }
    }

    ResolvedValue { value: current_value, source: current_source, overridden }
}

#[allow(clippy::too_many_arguments)] // Internal accumulator helper for resolve_key passes.
fn apply_layer_value(
    strategy: MergeStrategy,
    current_value: &mut Value,
    current_source: &mut LayerScope,
    overridden: &mut Vec<(LayerScope, Value)>,
    had_explicit: &mut bool,
    new_scope: LayerScope,
    is_project: bool,
    new_val: Value,
) {
    let next = if *had_explicit || is_project {
        overridden.push((current_source.clone(), current_value.clone()));
        merge_values(strategy, current_value.clone(), new_val)
    } else {
        // First explicit non-project layer replaces Default for Replace and
        // ExtendingVec (matching `store::resolve` so users can remove default
        // items from `adds` lists like `files.hide`); SaturatingBool still latches.
        overridden.push((current_source.clone(), current_value.clone()));
        match strategy {
            MergeStrategy::Replace | MergeStrategy::ExtendingVec => new_val,
            MergeStrategy::SaturatingBool => merge_values(strategy, current_value.clone(), new_val),
        }
    };
    *current_value = next;
    *current_source = new_scope;
    *had_explicit = true;
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::schema::SchemaKind;

    fn make_entry(id: &str, default: Value, merge: MergeStrategy, project_allowed: bool, trust_gated: bool) -> SchemaEntry {
        SchemaEntry {
            id: id.into(),
            description: String::new(),
            default,
            kind: SchemaKind::Any,
            merge,
            project_allowed,
            trust_gated,
            legacy: None,
            dynamic_enum: None,
        }
    }

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn resolves_user_os_project_language_and_cli_layers_with_provenance() {
        let tab = make_entry("editor.tab_size", json!(4), MergeStrategy::Replace, true, false);
        let user_path = PathBuf::from("/u/settings.jsonc");
        let proj_path = PathBuf::from("/p/.dove/settings.jsonc");
        let cli_path = PathBuf::from("/tmp/override.jsonc");

        let layers = vec![
            ConfigLayer {
                scope: LayerScope::User(user_path.clone()),
                values: map(json!({
                    "editor.tab_size": 2,
                    "os.macos": { "editor.tab_size": 3 },
                    "[rust]": { "editor.tab_size": 4 }
                })),
                is_project: false,
            },
            ConfigLayer {
                scope: LayerScope::Project(proj_path.clone()),
                values: map(json!({
                    "editor.tab_size": 6,
                    "[python]": { "editor.tab_size": 8 }
                })),
                is_project: true,
            },
        ];

        // Plain macOS context: project wins over user & OS.
        let r = resolve_key(&tab, &layers, &ResolveContext { project_trusted: true, language: None, os: "macos" });
        assert_eq!(r.value, json!(6));
        assert_eq!(r.source, LayerScope::Project(proj_path.clone()));

        // Python language context: project's [python] block wins.
        let r_py = resolve_key(&tab, &layers, &ResolveContext { project_trusted: true, language: Some("python"), os: "macos" });
        assert_eq!(r_py.value, json!(8));
        assert_eq!(r_py.source, LayerScope::Language { language: "python".into(), path: proj_path.clone() });

        // Rust language context: user's [rust] block beats project's generic key.
        let r_rs = resolve_key(&tab, &layers, &ResolveContext { project_trusted: true, language: Some("rust"), os: "macos" });
        assert_eq!(r_rs.value, json!(4));
        assert_eq!(r_rs.source, LayerScope::Language { language: "rust".into(), path: user_path });

        // CLI overlay beats everything.
        let mut with_cli = layers.clone();
        with_cli.push(ConfigLayer {
            scope: LayerScope::CliOverlay(cli_path.clone()),
            values: map(json!({ "editor.tab_size": 12 })),
            is_project: false,
        });
        let r_cli = resolve_key(&tab, &with_cli, &ResolveContext { project_trusted: true, language: Some("python"), os: "macos" });
        assert_eq!(r_cli.value, json!(12));
        assert_eq!(r_cli.source, LayerScope::CliOverlay(cli_path));
    }

    #[test]
    fn user_os_override_beats_profile_generic_key() {
        let tab = make_entry("editor.tab_size", json!(4), MergeStrategy::Replace, true, false);
        let user_path = PathBuf::from("/u/settings.jsonc");
        let prof_path = PathBuf::from("/u/profiles/work/settings.jsonc");
        let layers = vec![
            ConfigLayer {
                scope: LayerScope::User(user_path.clone()),
                values: map(json!({ "os.macos": { "editor.tab_size": 3 } })),
                is_project: false,
            },
            ConfigLayer {
                scope: LayerScope::Profile { name: "work".into(), path: prof_path },
                values: map(json!({ "editor.tab_size": 2 })),
                is_project: false,
            },
        ];
        let r = resolve_key(&tab, &layers, &ResolveContext { project_trusted: true, language: None, os: "macos" });
        assert_eq!(r.value, json!(3));
        assert_eq!(r.source, LayerScope::Os { os: "macos".into(), path: user_path });
    }

    #[test]
    fn trust_gating_blocks_untrusted_project_overrides() {
        let allow_run = make_entry("agents.allow.run", json!("ask"), MergeStrategy::Replace, true, true);
        let layers = vec![ConfigLayer {
            scope: LayerScope::Project(PathBuf::from("/p/.dove/settings.jsonc")),
            values: map(json!({ "agents.allow.run": "allow" })),
            is_project: true,
        }];

        let untrusted = resolve_key(&allow_run, &layers, &ResolveContext { project_trusted: false, language: None, os: "macos" });
        assert_eq!(untrusted.value, json!("ask"));
        assert_eq!(untrusted.source, LayerScope::Default);

        let trusted = resolve_key(&allow_run, &layers, &ResolveContext { project_trusted: true, language: None, os: "macos" });
        assert_eq!(trusted.value, json!("allow"));
    }

    #[test]
    fn saturating_bool_and_extending_vec_combinators_work() {
        let latch = make_entry("security.strict", json!(false), MergeStrategy::SaturatingBool, true, false);
        let list = make_entry("agents.allowed_commands", json!(["cargo check"]), MergeStrategy::ExtendingVec, true, false);
        let layers = vec![
            ConfigLayer {
                scope: LayerScope::User(PathBuf::from("/u/settings.jsonc")),
                values: map(json!({ "security.strict": true, "agents.allowed_commands": ["cargo test"] })),
                is_project: false,
            },
            ConfigLayer {
                scope: LayerScope::Project(PathBuf::from("/p/.dove/settings.jsonc")),
                values: map(json!({ "security.strict": false, "agents.allowed_commands": ["cargo test", "npm test"] })),
                is_project: true,
            },
        ];

        let r_latch = resolve_key(&latch, &layers, &ResolveContext::default());
        assert_eq!(r_latch.value, json!(true), "SaturatingBool stays true once set");

        // User replaces Default (`["cargo check"]`), then Project extends User.
        let r_list = resolve_key(&list, &layers, &ResolveContext::default());
        assert_eq!(r_list.value, json!(["cargo test", "npm test"]));

        // When User does not set it, Project extends Default.
        let proj_only = vec![layers[1].clone()];
        let r_proj_only = resolve_key(&list, &proj_only, &ResolveContext::default());
        assert_eq!(r_proj_only.value, json!(["cargo check", "cargo test", "npm test"]));
    }
}
