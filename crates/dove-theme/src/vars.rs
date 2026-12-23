//! Reusable `vars` palette alias resolution with cycle detection.
//!
//! Theme files may declare a top-level `"vars"` map of named color strings and
//! reference them anywhere in the theme via `"$name"` or `"var(name)"`.
//! Variables may reference other variables recursively; cyclic or missing
//! references produce clear diagnostic errors.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Result, bail};
use serde_json::{Map, Value};

/// Extract a variable reference name from `"$name"` or `"var(name)"`.
pub fn parse_var_ref(input: &str) -> Option<&str> {
    let trimmed = input.trim();
    if let Some(name) = trimmed.strip_prefix('$') {
        let name = name.trim();
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.') {
            return Some(name);
        }
    }
    if let Some(inner) = trimmed.strip_prefix("var(").and_then(|s| s.strip_suffix(')')) {
        let name = inner.trim();
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.') {
            return Some(name);
        }
    }
    None
}

/// Resolve all variable definitions in `raw_vars` recursively, detecting cycles
/// and unknown variable references.
pub fn resolve_var_table(raw_vars: &Map<String, Value>) -> Result<BTreeMap<String, String>> {
    let mut raw_map: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in raw_vars {
        let Some(s) = v.as_str() else {
            bail!("theme variable {k:?} must be a string");
        };
        raw_map.insert(k.clone(), s.to_owned());
    }

    let mut resolved = BTreeMap::new();
    for name in raw_map.keys() {
        let mut stack = Vec::new();
        let mut visiting = HashSet::new();
        let val = resolve_single(name, &raw_map, &mut resolved, &mut stack, &mut visiting)?;
        resolved.insert(name.clone(), val);
    }
    Ok(resolved)
}

fn resolve_single(
    name: &str,
    raw: &BTreeMap<String, String>,
    resolved: &mut BTreeMap<String, String>,
    stack: &mut Vec<String>,
    visiting: &mut HashSet<String>,
) -> Result<String> {
    if let Some(existing) = resolved.get(name) {
        return Ok(existing.clone());
    }
    if !visiting.insert(name.to_owned()) {
        let mut cycle = stack.clone();
        cycle.push(name.to_owned());
        bail!("cyclic theme variable reference: {}", cycle.join(" -> "));
    }
    stack.push(name.to_owned());

    let Some(value) = raw.get(name) else {
        bail!("unknown theme variable: ${name}");
    };

    let result =
        if let Some(target) = parse_var_ref(value) { resolve_single(target, raw, resolved, stack, visiting)? } else { value.clone() };

    stack.pop();
    visiting.remove(name);
    resolved.insert(name.to_owned(), result.clone());
    Ok(result)
}

/// Substitute `"$name"` / `"var(name)"` strings throughout `value` using
/// `resolved_vars` (skipping the top-level `"vars"` object itself).
pub fn substitute_vars(value: &mut Value, resolved_vars: &BTreeMap<String, String>) -> Result<()> {
    substitute_inner(value, resolved_vars, true)
}

fn substitute_inner(value: &mut Value, vars: &BTreeMap<String, String>, is_root: bool) -> Result<()> {
    match value {
        Value::String(s) => {
            if let Some(name) = parse_var_ref(s) {
                let Some(replacement) = vars.get(name) else {
                    bail!("unknown theme variable: ${name}");
                };
                *s = replacement.clone();
            }
        }
        Value::Array(items) => {
            for item in items {
                substitute_inner(item, vars, false)?;
            }
        }
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if is_root && k == "vars" {
                    continue;
                }
                substitute_inner(v, vars, false)?;
            }
        }
        _ => {}
    }
    Ok(())
}
