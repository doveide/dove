//! Co-located setting specifications (`inventory`), merge combinators, and
//! Draft 2019-09 JSON Schema generation for user and project settings files.

use serde_json::{Map, Value, json};

/// A `const`-compatible default value for a setting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DefaultValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(&'static str),
    Strs(&'static [&'static str]),
}

impl DefaultValue {
    pub fn to_json(self) -> Value {
        match self {
            DefaultValue::Null => Value::Null,
            DefaultValue::Bool(b) => Value::Bool(b),
            DefaultValue::Int(n) => Value::from(n),
            DefaultValue::Float(n) => Value::from(n),
            DefaultValue::Str(s) => Value::from(s),
            DefaultValue::Strs(items) => Value::from(items.to_vec()),
        }
    }
}

/// Type and range constraints for per-field validation and JSON Schema generation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ValueSpec {
    Bool,
    Int { min: Option<i64>, max: Option<i64> },
    Float { min: Option<f64>, max: Option<f64> },
    String,
    Enum(&'static [&'static str]),
    StringList,
    Object,
    Any,
}

/// How higher-priority layers combine with lower-priority layers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergeStrategy {
    /// Higher-priority layer replaces the lower-priority value.
    #[default]
    Replace,
    /// Once `true` in any layer, stays `true` (monotonic boolean combinator).
    SaturatingBool,
    /// Union of array items: lower-priority items stay first, unique
    /// higher-priority items are appended in order.
    ExtendingVec,
}

/// Declarative metadata for a setting, registrable from any GPUI-free crate
/// via `inventory::submit!`.
#[derive(Clone, Copy, Debug)]
pub struct SettingSpec {
    pub id: &'static str,
    pub description: &'static str,
    pub default: DefaultValue,
    pub value_spec: ValueSpec,
    pub merge: MergeStrategy,
    pub project_allowed: bool,
    pub trust_gated: bool,
    pub legacy: Option<&'static str>,
}

inventory::collect!(SettingSpec);

/// All `SettingSpec` items registered via `inventory::submit!` across linked crates.
pub fn registered_specs() -> impl Iterator<Item = &'static SettingSpec> {
    inventory::iter::<SettingSpec>.into_iter()
}

/// Owned schema entry used for runtime validation and Draft 2019-09 JSON Schema
/// generation (allowing both `inventory`-registered specs and UI-registered
/// specs to share one validator and schema generator).
#[derive(Clone, Debug)]
pub struct SchemaEntry {
    pub id: String,
    pub description: String,
    pub default: Value,
    pub kind: SchemaKind,
    pub merge: MergeStrategy,
    pub project_allowed: bool,
    pub trust_gated: bool,
    pub legacy: Option<String>,
    pub dynamic_enum: Option<DynamicEnumKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DynamicEnumKind {
    Theme,
    Font,
    Language,
    Action,
}

#[derive(Clone, Debug)]
pub enum SchemaKind {
    Bool,
    Int { min: Option<i64>, max: Option<i64> },
    Float { min: Option<f64>, max: Option<f64> },
    String,
    Enum { values: Vec<Value>, descriptions: Vec<String> },
    StringList,
    Object,
    Any,
}

impl From<&SettingSpec> for SchemaEntry {
    fn from(spec: &SettingSpec) -> Self {
        let kind = match spec.value_spec {
            ValueSpec::Bool => SchemaKind::Bool,
            ValueSpec::Int { min, max } => SchemaKind::Int { min, max },
            ValueSpec::Float { min, max } => SchemaKind::Float { min, max },
            ValueSpec::String => SchemaKind::String,
            ValueSpec::Enum(vals) => SchemaKind::Enum { values: vals.iter().map(|s| Value::from(*s)).collect(), descriptions: Vec::new() },
            ValueSpec::StringList => SchemaKind::StringList,
            ValueSpec::Object => SchemaKind::Object,
            ValueSpec::Any => SchemaKind::Any,
        };
        Self {
            id: spec.id.to_owned(),
            description: spec.description.to_owned(),
            default: spec.default.to_json(),
            kind,
            merge: spec.merge,
            project_allowed: spec.project_allowed,
            trust_gated: spec.trust_gated,
            legacy: spec.legacy.map(str::to_owned),
            dynamic_enum: None,
        }
    }
}

/// Dynamic choices discovered at runtime (installed themes, fonts, languages,
/// actions) injected into the generated JSON Schema.
#[derive(Clone, Debug, Default)]
pub struct DynamicEnums {
    pub themes: Vec<String>,
    pub fonts: Vec<String>,
    pub languages: Vec<String>,
    pub actions: Vec<String>,
}

/// Which settings file the generated JSON Schema targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaTarget {
    /// User settings (`settings.jsonc` / `settings.json`): all settings plus
    /// `schema_version`, OS override blocks, and `[language]` override blocks.
    User,
    /// Project settings (`.dove/settings.jsonc` / `.dove/settings.json`): only
    /// settings allowed at project scope plus `[language]` override blocks.
    Project,
}

/// Generate a Draft 2019-09 JSON Schema document for user or project settings.
pub fn generate_schema(entries: &[SchemaEntry], target: SchemaTarget, dynamic: &DynamicEnums) -> Value {
    let mut properties = Map::new();

    if target == SchemaTarget::User {
        properties.insert(
            "schema_version".to_owned(),
            json!({
                "type": "integer",
                "minimum": 1,
                "default": crate::migrations::CURRENT_SCHEMA_VERSION,
                "description": "Configuration schema version used for in-memory migrations."
            }),
        );
    }

    let mut lang_properties = Map::new();

    for entry in entries {
        if target == SchemaTarget::Project && !entry.project_allowed {
            continue;
        }
        let prop = property_schema(entry, dynamic);
        if entry.project_allowed {
            lang_properties.insert(entry.id.clone(), prop.clone());
        }
        properties.insert(entry.id.clone(), prop);
    }

    let lang_override_schema = json!({
        "type": "object",
        "description": "Per-language setting overrides (e.g. \"[rust]\", \"[python]\").",
        "properties": lang_properties,
    });

    // Explicit entries for known languages so JSON LSP offers completions for `[rust]`, etc.
    for lang in &dynamic.languages {
        properties.entry(format!("[{lang}]")).or_insert_with(|| lang_override_schema.clone());
    }

    let mut pattern_properties = Map::new();
    pattern_properties.insert("^\\[[^\\]]+\\]$".to_owned(), lang_override_schema);

    if target == SchemaTarget::User {
        let os_override_schema = json!({
            "type": "object",
            "description": "Platform-specific setting overrides (os.macos, os.windows, os.linux).",
            "properties": properties.clone(),
        });
        pattern_properties.insert("^os\\.(macos|windows|linux)$".to_owned(), os_override_schema);
    }

    let (title, description) = match target {
        SchemaTarget::User => (
            "Dove user settings (settings.jsonc)",
            "User-level Dove settings. Supports comments, trailing commas, OS overrides (os.macos/os.windows/os.linux), and language overrides (\"[rust]\").",
        ),
        SchemaTarget::Project => (
            "Dove project settings (.dove/settings.jsonc)",
            "Project-scoped Dove settings committed with a repository. Only project-allowed keys apply.",
        ),
    };

    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "title": title,
        "description": description,
        "type": "object",
        "properties": properties,
        "patternProperties": pattern_properties,
    })
}

fn property_schema(entry: &SchemaEntry, dynamic: &DynamicEnums) -> Value {
    let mut prop = Map::new();
    prop.insert("description".to_owned(), Value::from(entry.description.as_str()));
    if !entry.default.is_null() {
        prop.insert("default".to_owned(), entry.default.clone());
    }
    match &entry.kind {
        SchemaKind::Bool => {
            prop.insert("type".to_owned(), Value::from("boolean"));
        }
        SchemaKind::Int { min, max } => {
            prop.insert("type".to_owned(), Value::from("integer"));
            if let Some(min) = min {
                prop.insert("minimum".to_owned(), Value::from(*min));
            }
            if let Some(max) = max {
                prop.insert("maximum".to_owned(), Value::from(*max));
            }
        }
        SchemaKind::Float { min, max } => {
            prop.insert("type".to_owned(), Value::from("number"));
            if let Some(min) = min {
                prop.insert("minimum".to_owned(), Value::from(*min));
            }
            if let Some(max) = max {
                prop.insert("maximum".to_owned(), Value::from(*max));
            }
        }
        SchemaKind::String => {
            prop.insert("type".to_owned(), Value::from("string"));
        }
        SchemaKind::Enum { values, descriptions } => {
            prop.insert("enum".to_owned(), Value::Array(values.clone()));
            if !descriptions.is_empty() {
                prop.insert("enumDescriptions".to_owned(), Value::Array(descriptions.iter().map(|d| Value::from(d.as_str())).collect()));
            }
        }
        SchemaKind::StringList => {
            prop.insert("type".to_owned(), Value::from("array"));
            prop.insert("items".to_owned(), json!({ "type": "string" }));
        }
        SchemaKind::Object => {
            prop.insert("type".to_owned(), Value::from("object"));
        }
        SchemaKind::Any => {}
    }

    if let Some(dyn_kind) = entry.dynamic_enum {
        let extras = match dyn_kind {
            DynamicEnumKind::Theme => &dynamic.themes,
            DynamicEnumKind::Font => &dynamic.fonts,
            DynamicEnumKind::Language => &dynamic.languages,
            DynamicEnumKind::Action => &dynamic.actions,
        };
        if !extras.is_empty() {
            if matches!(dyn_kind, DynamicEnumKind::Font) {
                // Fonts are open-ended: expose suggestions as `examples` rather
                // than a restrictive `enum` so any installed font validates cleanly.
                let examples: Vec<Value> = extras.iter().map(|item| Value::from(item.as_str())).collect();
                prop.insert("examples".to_owned(), Value::Array(examples));
            } else if matches!(dyn_kind, DynamicEnumKind::Theme) && matches!(entry.kind, SchemaKind::Any) {
                // `appearance.theme` accepts either a flat theme ID/mode string
                // or a structured `{ mode, dark, light }` auto-slot object.
                let mut choices: Vec<Value> = Vec::new();
                let mut slot_choices: Vec<Value> = Vec::new();
                for item in extras {
                    let v = Value::from(item.as_str());
                    if !choices.contains(&v) {
                        choices.push(v.clone());
                    }
                    if item != "system" && !slot_choices.contains(&v) {
                        slot_choices.push(v);
                    }
                }
                prop.insert(
                    "oneOf".to_owned(),
                    json!([
                        {
                            "type": "string",
                            "enum": choices,
                        },
                        {
                            "type": "object",
                            "properties": {
                                "mode": {
                                    "type": "string",
                                    "enum": ["system", "dark", "light"],
                                    "default": "system",
                                    "description": "Follow the OS appearance (`system`) or lock to `dark` / `light`."
                                },
                                "dark": {
                                    "type": "string",
                                    "enum": slot_choices,
                                    "default": "dark",
                                    "description": "Theme ID used when dark appearance is active."
                                },
                                "light": {
                                    "type": "string",
                                    "enum": slot_choices,
                                    "default": "light",
                                    "description": "Theme ID used when light appearance is active."
                                }
                            }
                        }
                    ]),
                );
            } else {
                let mut choices: Vec<Value> = prop.get("enum").and_then(Value::as_array).cloned().unwrap_or_default();
                for item in extras {
                    let v = Value::from(item.as_str());
                    if !choices.contains(&v) {
                        choices.push(v);
                    }
                }
                prop.insert("enum".to_owned(), Value::Array(choices));
            }
        }
    }

    Value::Object(prop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_distinct_user_and_project_draft_2019_09_schemas() {
        let entries = vec![
            SchemaEntry {
                id: "editor.tab_size".into(),
                description: "Tab width".into(),
                default: json!(4),
                kind: SchemaKind::Int { min: Some(1), max: Some(16) },
                merge: MergeStrategy::Replace,
                project_allowed: true,
                trust_gated: false,
                legacy: None,
                dynamic_enum: None,
            },
            SchemaEntry {
                id: "appearance.theme".into(),
                description: "Color theme".into(),
                default: json!("system"),
                kind: SchemaKind::Enum { values: vec![json!("dark"), json!("light"), json!("system")], descriptions: vec![] },
                merge: MergeStrategy::Replace,
                project_allowed: false,
                trust_gated: false,
                legacy: Some("/theme".into()),
                dynamic_enum: Some(DynamicEnumKind::Theme),
            },
            SchemaEntry {
                id: "terminal.shell".into(),
                description: "Default shell".into(),
                default: Value::Null,
                kind: SchemaKind::Object,
                merge: MergeStrategy::Replace,
                project_allowed: false,
                trust_gated: false,
                legacy: Some("/terminal_shell".into()),
                dynamic_enum: None,
            },
        ];
        let dyn_enums = DynamicEnums { themes: vec!["solarized".into()], languages: vec!["rust".into()], ..DynamicEnums::default() };

        let user = generate_schema(&entries, SchemaTarget::User, &dyn_enums);
        assert_eq!(user["$schema"], "https://json-schema.org/draft/2019-09/schema");
        assert!(user["properties"].get("schema_version").is_some());
        assert!(user["properties"].get("terminal.shell").is_some(), "Def::Null settings included");
        assert!(user["properties"].get("[rust]").is_some(), "dynamic language block included");
        let theme_enum = user["properties"]["appearance.theme"]["enum"].as_array().unwrap();
        assert!(theme_enum.contains(&json!("solarized")));

        let project = generate_schema(&entries, SchemaTarget::Project, &dyn_enums);
        assert!(project["properties"].get("editor.tab_size").is_some());
        assert!(project["properties"].get("appearance.theme").is_none(), "user-only setting excluded from project schema");
        assert!(project["properties"].get("schema_version").is_none());
    }
}
