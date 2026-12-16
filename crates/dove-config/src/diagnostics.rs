//! Per-field fallible validation and deduplicated structured diagnostics.
//!
//! When a settings file is syntactically valid JSONC, each key is validated
//! independently against its [`SchemaEntry`]. A single bad value (wrong type,
//! out-of-range number, unknown enum variant) emits a structured warning and
//! falls back to the inherited/default value for that key alone while every
//! other valid setting in the file continues working.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value};

use crate::{
    jsonc,
    schema::{SchemaEntry, SchemaKind},
};

/// Severity of a configuration diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Severity {
    /// A single field is invalid and fell back to its default/inherited value.
    Warning,
    /// The file itself cannot be parsed (syntax error or non-object root).
    Error,
}

/// A structured, user-facing diagnostic for a configuration file or field.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConfigDiagnostic {
    pub severity: Severity,
    pub path: PathBuf,
    /// The offending setting key, or `None` for file-level syntax errors.
    pub key: Option<String>,
    pub message: String,
    /// 1-based line number in the file, when known.
    pub line: Option<usize>,
    /// 1-based column number in the file, when known.
    pub column: Option<usize>,
}

impl ConfigDiagnostic {
    /// Format a concise one-line human-readable summary for banners and CLI output.
    pub fn summary(&self) -> String {
        let loc = match (self.line, self.column) {
            (Some(l), Some(c)) => format!(" (line {l}, col {c})"),
            (Some(l), None) => format!(" (line {l})"),
            _ => String::new(),
        };
        match &self.key {
            Some(key) => format!("{key}{loc}: {}", self.message),
            None => format!("{}{loc}", self.message),
        }
    }
}

/// Validate a single setting value against its [`SchemaEntry`].
/// `Value::Null` is always treated as "unset" and accepted.
pub fn validate_value(entry: &SchemaEntry, value: &Value) -> Result<(), String> {
    if value.is_null() {
        return Ok(());
    }
    match &entry.kind {
        SchemaKind::Bool => {
            if value.is_boolean() {
                Ok(())
            } else {
                Err(format!("expected true or false, got {}", value_type_name(value)))
            }
        }
        SchemaKind::Int { min, max } => {
            let Some(n) = value.as_i64() else {
                return Err(format!("expected an integer, got {}", value_type_name(value)));
            };
            if let Some(lo) = min
                && n < *lo
            {
                return Err(format!("value {n} is below minimum {lo}"));
            }
            if let Some(hi) = max
                && n > *hi
            {
                return Err(format!("value {n} exceeds maximum {hi}"));
            }
            Ok(())
        }
        SchemaKind::Float { min, max } => {
            let Some(n) = value.as_f64().filter(|f| f.is_finite()) else {
                return Err(format!("expected a number, got {}", value_type_name(value)));
            };
            if let Some(lo) = min
                && n < *lo
            {
                return Err(format!("value {n} is below minimum {lo}"));
            }
            if let Some(hi) = max
                && n > *hi
            {
                return Err(format!("value {n} exceeds maximum {hi}"));
            }
            Ok(())
        }
        SchemaKind::String => {
            if value.is_string() {
                Ok(())
            } else {
                Err(format!("expected a string, got {}", value_type_name(value)))
            }
        }
        SchemaKind::Enum { values, .. } => {
            let matches = values.iter().any(|allowed| values_match(allowed, value));
            if matches {
                Ok(())
            } else {
                let choices: Vec<String> = values.iter().map(format_choice).collect();
                Err(format!("invalid value {}; expected one of: {}", format_choice(value), choices.join(", ")))
            }
        }
        SchemaKind::StringList => {
            let Some(items) = value.as_array() else {
                return Err(format!("expected an array of strings, got {}", value_type_name(value)));
            };
            if let Some((idx, bad)) = items.iter().enumerate().find(|(_, item)| !item.is_string()) {
                return Err(format!("item {idx} must be a string, got {}", value_type_name(bad)));
            }
            Ok(())
        }
        SchemaKind::Object => {
            if value.is_object() {
                Ok(())
            } else {
                Err(format!("expected an object, got {}", value_type_name(value)))
            }
        }
        SchemaKind::Any => Ok(()),
    }
}

fn values_match(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => na.as_f64() == nb.as_f64(),
        _ => a == b,
    }
}

fn format_choice(v: &Value) -> String {
    match v {
        Value::String(s) => format!("\"{s}\""),
        other => other.to_string(),
    }
}

fn value_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Validate every field in `raw` independently. Valid keys (and unknown keys
/// kept for forward compatibility) are returned in the cleaned map; invalid
/// keys are omitted so they fall back to defaults, and their deduplicated
/// diagnostics are returned alongside.
pub fn validate_layer<'a>(
    path: &Path,
    raw: &Map<String, Value>,
    source_text: Option<&str>,
    lookup: impl Fn(&str) -> Option<&'a SchemaEntry>,
) -> (Map<String, Value>, Vec<ConfigDiagnostic>) {
    let mut valid = Map::new();
    let mut diagnostics = Vec::new();
    let mut seen: HashSet<(Option<String>, String)> = HashSet::new();

    for (key, value) in raw {
        // Validate language override blocks (`"[rust]": { ... }`) and OS blocks (`"os.macos": { ... }`) recursively.
        if is_language_block(key) || is_os_block(key) {
            let Some(sub_map) = value.as_object() else {
                let msg = format!("expected an object, got {}", value_type_name(value));
                if seen.insert((Some(key.clone()), msg.clone())) {
                    let loc = source_text.and_then(|src| jsonc::find_key_location(src, key));
                    diagnostics.push(ConfigDiagnostic {
                        severity: Severity::Warning,
                        path: path.to_path_buf(),
                        key: Some(key.clone()),
                        message: msg,
                        line: loc.map(|(l, _)| l),
                        column: loc.map(|(_, c)| c),
                    });
                }
                continue;
            };
            let mut valid_sub = Map::new();
            for (sub_key, sub_val) in sub_map {
                if let Some(spec) = lookup(sub_key)
                    && let Err(msg) = validate_value(spec, sub_val)
                {
                    let compound = format!("{key}.{sub_key}");
                    if seen.insert((Some(compound.clone()), msg.clone())) {
                        let loc = source_text.and_then(|src| jsonc::find_key_location(src, key));
                        diagnostics.push(ConfigDiagnostic {
                            severity: Severity::Warning,
                            path: path.to_path_buf(),
                            key: Some(compound),
                            message: msg,
                            line: loc.map(|(l, _)| l),
                            column: loc.map(|(_, c)| c),
                        });
                    }
                    continue;
                }
                valid_sub.insert(sub_key.clone(), sub_val.clone());
            }
            valid.insert(key.clone(), Value::Object(valid_sub));
            continue;
        }

        if let Some(spec) = lookup(key)
            && let Err(msg) = validate_value(spec, value)
        {
            if seen.insert((Some(key.clone()), msg.clone())) {
                let loc = source_text.and_then(|src| jsonc::find_key_location(src, key));
                diagnostics.push(ConfigDiagnostic {
                    severity: Severity::Warning,
                    path: path.to_path_buf(),
                    key: Some(key.clone()),
                    message: msg,
                    line: loc.map(|(l, _)| l),
                    column: loc.map(|(_, c)| c),
                });
            }
            continue;
        }
        valid.insert(key.clone(), value.clone());
    }

    (valid, diagnostics)
}

pub fn is_language_block(key: &str) -> bool {
    key.starts_with('[') && key.ends_with(']') && key.len() > 2
}

pub fn is_os_block(key: &str) -> bool {
    matches!(key, "os.macos" | "os.windows" | "os.linux")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::schema::MergeStrategy;

    #[test]
    fn isolates_single_invalid_field_while_keeping_all_valid_fields() {
        let specs = [
            SchemaEntry {
                id: "editor.tab_size".into(),
                description: String::new(),
                default: json!(4),
                kind: SchemaKind::Int { min: Some(1), max: Some(16) },
                merge: MergeStrategy::Replace,
                project_allowed: true,
                trust_gated: false,
                legacy: None,
                dynamic_enum: None,
            },
            SchemaEntry {
                id: "editor.format_on_save".into(),
                description: String::new(),
                default: json!(false),
                kind: SchemaKind::Bool,
                merge: MergeStrategy::Replace,
                project_allowed: true,
                trust_gated: false,
                legacy: None,
                dynamic_enum: None,
            },
        ];
        let src = "{\n  \"editor.tab_size\": 999,\n  \"editor.format_on_save\": true\n}\n";
        let raw = jsonc::parse_object(src).unwrap().unwrap();
        let (clean, diags) = validate_layer(Path::new("settings.jsonc"), &raw, Some(src), |id| specs.iter().find(|s| s.id == id));

        assert!(!clean.contains_key("editor.tab_size"), "invalid key dropped");
        assert_eq!(clean["editor.format_on_save"], json!(true), "valid key preserved");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].key.as_deref(), Some("editor.tab_size"));
        assert_eq!(diags[0].line, Some(2));
        assert!(diags[0].message.contains("maximum 16"));
    }

    #[test]
    fn rejects_non_object_override_blocks_and_float_ints() {
        let tab = SchemaEntry {
            id: "editor.tab_size".into(),
            description: String::new(),
            default: json!(4),
            kind: SchemaKind::Int { min: Some(1), max: Some(16) },
            merge: MergeStrategy::Replace,
            project_allowed: true,
            trust_gated: false,
            legacy: None,
            dynamic_enum: None,
        };
        assert!(validate_value(&tab, &json!(4.0)).is_err());
        assert!(validate_value(&tab, &json!(1e30)).is_err());
        assert!(validate_value(&tab, &json!(4)).is_ok());

        let src = "{\n  \"os.macos\": 123,\n  \"[rust]\": \"bad\"\n}\n";
        let raw = jsonc::parse_object(src).unwrap().unwrap();
        let (clean, diags) = validate_layer(Path::new("settings.jsonc"), &raw, Some(src), |_| None);
        assert!(clean.is_empty());
        assert_eq!(diags.len(), 2);
    }
}
