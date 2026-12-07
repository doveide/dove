//! Rust values as Rust shows them. lldb without Rust's formatters (lldb-dap
//! on Windows reads the PDB) gives a struct's value as its type name and a
//! reference's as an address, and names the types C's way. From the
//! children dove has read, these say `150ms`, `EditStream { pending: 3 }`,
//! `&Settings { … }`, and name the types `Duration`, `u32`, `Option<Instant>`.

use dove_dap::protocol::Variable;

/// Longest struct summary written out; longer ones fold to `{ … }`.
const MAX_SUMMARY: usize = 44;
/// Most fields written out in a summary.
const MAX_FIELDS: usize = 3;

/// Whether `value` says nothing a person reads (a type name, an address,
/// `{...}`), so its children should be read to say it.
pub fn needs_children(variable: &Variable) -> bool {
    variable.variables_reference > 0 && unhelpful(&variable.value, variable.type_.as_deref().unwrap_or_default())
}

fn unhelpful(value: &str, type_: &str) -> bool {
    let value = value.trim();
    value.is_empty()
        || value == type_
        || value.starts_with('{')
        || (value.starts_with("0x") && reference(type_).is_some())
        || (!type_.is_empty() && short_type(value) == short_type(type_))
}

/// What `variable` reads as in Rust, from its children (`children` finds a
/// reference's, when read): `None` when its own value says it already, or
/// its children are not read yet.
pub fn summary<'a>(variable: &Variable, children: &dyn Fn(i64) -> Option<&'a [Variable]>) -> Option<String> {
    summarise(variable, children, 0)
}

fn summarise<'a>(variable: &Variable, children: &dyn Fn(i64) -> Option<&'a [Variable]>, depth: usize) -> Option<String> {
    let type_ = variable.type_.as_deref().unwrap_or_default();
    if !needs_children(variable) {
        return None;
    }
    let fields = children(variable.variables_reference)?;
    let short = short_type(type_);
    let (prefix, inner) = match reference(type_) {
        Some((mutable, inner)) => (if mutable { "&mut " } else { "&" }, short_type(inner)),
        None => ("", short),
    };
    if inner.ends_with("Duration")
        && let Some(duration) = duration(fields, children)
    {
        return Some(format!("{prefix}{duration}"));
    }
    // A tuple newtype (std's `Nanoseconds`, a niche-carrying index) reads
    // as what it holds, as the design's `nanos 150000000`.
    if let [only] = fields
        && only.name == "__0"
    {
        let value = if needs_children(only) { summarise(only, children, depth + 1)? } else { only.value.trim().to_owned() };
        return Some(format!("{prefix}{value}"));
    }
    let name = inner.split('<').next().unwrap_or(&inner).to_owned();
    if fields.is_empty() {
        return Some(format!("{prefix}{name}"));
    }
    // Written out while every field reads short; else folded.
    let written: Option<Vec<String>> = (depth == 0 && fields.len() <= MAX_FIELDS)
        .then(|| {
            fields
                .iter()
                .map(|field| {
                    let value = if needs_children(field) { summarise(field, children, depth + 1)? } else { field.value.trim().to_owned() };
                    (!value.contains('{') || value.ends_with("{ … }")).then(|| format!("{}: {value}", field.name))
                })
                .collect()
        })
        .flatten();
    match written {
        Some(parts) if prefix.is_empty() && name.len() + parts.iter().map(|part| part.len() + 2).sum::<usize>() + 4 <= MAX_SUMMARY => {
            Some(format!("{name} {{ {} }}", parts.join(", ")))
        }
        _ => Some(format!("{prefix}{name} {{ … }}")),
    }
}

/// `150ms`, `1.5s`, `0ns`: a `Duration`'s `secs` and `nanos` the way its
/// `Debug` writes them. `nanos` is a newtype in newer std (`nanos.__0`).
fn duration<'a>(fields: &[Variable], children: &dyn Fn(i64) -> Option<&'a [Variable]>) -> Option<String> {
    let number = |name: &str| -> Option<u64> {
        let field = fields.iter().find(|field| field.name == name)?;
        match field.value.trim().parse() {
            Ok(value) => Some(value),
            Err(_) => children(field.variables_reference)?.first()?.value.trim().parse().ok(),
        }
    };
    Some(format_duration(number("secs")?, number("nanos")?))
}

fn format_duration(secs: u64, nanos: u64) -> String {
    let decimal = |whole: u64, fraction: u64, digits: usize, unit: &str| {
        let fraction = format!("{fraction:0digits$}");
        let fraction = fraction.trim_end_matches('0');
        if fraction.is_empty() { format!("{whole}{unit}") } else { format!("{whole}.{fraction}{unit}") }
    };
    if secs > 0 {
        decimal(secs, nanos, 9, "s")
    } else if nanos >= 1_000_000 {
        decimal(nanos / 1_000_000, nanos % 1_000_000, 6, "ms")
    } else if nanos >= 1_000 {
        decimal(nanos / 1_000, nanos % 1_000, 3, "µs")
    } else {
        format!("{nanos}ns")
    }
}

/// A reference type's mutability and the type it points at: `&T`,
/// `&mut T`, and how the PDB names them (`ref$<T>`, `ref_mut$<T>`, `T *`).
fn reference(type_: &str) -> Option<(bool, &str)> {
    let type_ = type_.trim();
    if let Some(inner) = type_.strip_prefix("&mut ") {
        return Some((true, inner));
    }
    if let Some(inner) = type_.strip_prefix('&') {
        return Some((false, inner));
    }
    if let Some(inner) = type_.strip_prefix("ref_mut$<").and_then(|rest| rest.strip_suffix('>')) {
        return Some((true, inner));
    }
    if let Some(inner) = type_.strip_prefix("ref$<").and_then(|rest| rest.strip_suffix('>')) {
        return Some((false, inner));
    }
    type_.strip_suffix('*').map(|inner| (false, inner.trim_end()))
}

/// A type as Rust code names it, without module paths: `Duration` for
/// `core::time::Duration`, `Option<Instant>`, `u32` for `unsigned int`,
/// `&Settings` for `ref$<dove_git::settings::Settings>`.
pub fn short_type(type_: &str) -> String {
    let type_ = type_.trim();
    if let Some((mutable, inner)) = reference(type_) {
        return format!("{}{}", if mutable { "&mut " } else { "&" }, short_type(inner));
    }
    let primitive = match type_ {
        "unsigned char" => Some("u8"),
        "unsigned short" => Some("u16"),
        "unsigned int" | "unsigned long" => Some("u32"),
        "unsigned __int64" | "unsigned long long" => Some("u64"),
        "signed char" | "char" => Some("i8"),
        "short" => Some("i16"),
        "int" | "long" => Some("i32"),
        "__int64" | "long long" => Some("i64"),
        "double" => Some("f64"),
        "float" => Some("f32"),
        _ => None,
    };
    if let Some(primitive) = primitive {
        return primitive.to_owned();
    }
    // `enum2$<T>` wraps an enum's name in the PDB.
    if let Some(inner) = type_.strip_prefix("enum2$<").and_then(|rest| rest.strip_suffix('>')) {
        return short_type(inner);
    }
    // Drop every path's modules: keep the segment after the last `::` of
    // each name, generic arguments included.
    let mut out = String::with_capacity(type_.len());
    let mut name = String::new();
    let flush = |name: &mut String, out: &mut String| {
        out.push_str(name.rsplit("::").next().unwrap_or(name));
        name.clear();
    };
    let mut chars = type_.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_alphanumeric() || ch == '_' || ch == '$' {
            name.push(ch);
        } else if ch == ':' && chars.peek() == Some(&':') {
            chars.next();
            name.push_str("::");
        } else {
            flush(&mut name, &mut out);
            out.push(ch);
        }
    }
    flush(&mut name, &mut out);
    // The PDB spaces closing brackets (`Option<u64> >`).
    out.replace(" >", ">").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn var(name: &str, value: &str, type_: &str, reference: i64) -> Variable {
        Variable {
            name: name.into(),
            value: value.into(),
            type_: Some(type_.into()),
            variables_reference: reference,
            ..Default::default()
        }
    }

    #[test]
    fn types_read_as_rust() {
        assert_eq!(short_type("core::time::Duration"), "Duration");
        assert_eq!(short_type("core::option::Option<std::time::Instant>"), "Option<Instant>");
        assert_eq!(short_type("unsigned int"), "u32");
        assert_eq!(short_type("ref$<dove_git::settings::Settings>"), "&Settings");
        assert_eq!(short_type("ref_mut$<gpui::app::App>"), "&mut App");
        assert_eq!(short_type("enum2$<core::option::Option<u64> >"), "Option<u64>");
        assert_eq!(short_type("bool"), "bool");
    }

    #[test]
    fn durations_read_as_debug_prints_them() {
        assert_eq!(format_duration(0, 150_000_000), "150ms");
        assert_eq!(format_duration(1, 500_000_000), "1.5s");
        assert_eq!(format_duration(0, 0), "0ns");
        assert_eq!(format_duration(0, 2_500), "2.5µs");
        assert_eq!(format_duration(3, 0), "3s");
    }

    #[test]
    fn structs_read_from_their_children() {
        let children = |reference: i64| -> Option<&'static [Variable]> {
            use std::sync::LazyLock;
            static DURATION: LazyLock<Vec<Variable>> = LazyLock::new(|| vec![var("secs", "0", "unsigned __int64", 0), var("nanos", "core::time::Nanoseconds", "core::time::Nanoseconds", 5)]);
            static NANOS: LazyLock<Vec<Variable>> = LazyLock::new(|| vec![var("__0", "150000000", "unsigned int", 0)]);
            static STREAM: LazyLock<Vec<Variable>> = LazyLock::new(|| vec![var("pending", "3", "unsigned int", 0)]);
            static SETTINGS: LazyLock<Vec<Variable>> = LazyLock::new(|| vec![var("gutter", "dove_git::settings::GutterSettings", "dove_git::settings::GutterSettings", 4)]);
            match reference {
                1 => Some(DURATION.as_slice()),
                5 => Some(NANOS.as_slice()),
                2 => Some(STREAM.as_slice()),
                3 => Some(SETTINGS.as_slice()),
                _ => None,
            }
        };
        let debounce = var("debounce", "core::time::Duration", "core::time::Duration", 1);
        assert_eq!(summary(&debounce, &children).as_deref(), Some("150ms"));
        let edits = var("edits", "dove_git::gutter::EditStream", "dove_git::gutter::EditStream", 2);
        assert_eq!(summary(&edits, &children).as_deref(), Some("EditStream { pending: 3 }"));
        let settings = var("settings", "0x000000fd1c4ff6c8", "ref$<dove_git::settings::Settings>", 3);
        assert_eq!(summary(&settings, &children).as_deref(), Some("&Settings { … }"));
        let nanos = var("nanos", "core::time::Nanoseconds", "core::time::Nanoseconds", 5);
        assert_eq!(summary(&nanos, &children).as_deref(), Some("150000000"));
        // Its own value says it: kept.
        assert_eq!(summary(&var("pending", "3", "unsigned int", 0), &children), None);
        // Children not read yet: nothing to say.
        assert_eq!(summary(&var("other", "a::B", "a::B", 9), &children), None);
    }
}
