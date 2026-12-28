//! How the explorer writes durations, counts and assertion values.

use std::time::Duration;

/// A test's or a run's time as the explorer shows it: `0ms`, `12ms`, `4.8s`,
/// `1m 05s`.
pub fn duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis < 1000 {
        format!("{millis}ms")
    } else if millis < 60_000 {
        format!("{:.1}s", duration.as_secs_f64())
    } else {
        let secs = duration.as_secs();
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// The first non-empty line of `text`, trimmed.
pub fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("")
}

/// A number written in source (`10_000`, `-3`, `0x1f`, `2.5`, `9976u32`)
/// as an integer or float, for the difference between two assertion values.
fn number(text: &str) -> Option<f64> {
    let text = text.trim().trim_matches('"');
    let digits: String = text.chars().filter(|&c| c != '_' && c != ',').collect();
    // Rust's literal suffixes: `9976u32`, `2.5f64`, `3usize`.
    const SUFFIXES: [&str; 14] = ["usize", "isize", "u128", "i128", "u64", "i64", "u32", "i32", "u16", "i16", "f64", "f32", "u8", "i8"];
    let digits = SUFFIXES.iter().find_map(|suffix| digits.strip_suffix(suffix)).unwrap_or(&digits);
    if let Some(hex) = digits.strip_prefix("0x") {
        return i64::from_str_radix(hex, 16).ok().map(|n| n as f64);
    }
    if digits.is_empty() || !digits.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+' || c == '.') {
        return None;
    }
    digits.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// `actual − expected` when both are numbers (`−24`, `+0.5`), written with
/// the grouping the values use (`−1_024` when they use `_`).
pub fn delta(actual: &str, expected: &str) -> Option<String> {
    let (a, e) = (number(actual)?, number(expected)?);
    let diff = a - e;
    if diff == 0. {
        return None;
    }
    let sign = if diff < 0. { '\u{2212}' } else { '+' };
    let magnitude = diff.abs();
    let body = if magnitude.fract() == 0. && magnitude < 1e15 {
        let separator = if actual.contains('_') || expected.contains('_') {
            Some('_')
        } else if actual.contains(',') || expected.contains(',') {
            Some(',')
        } else {
            None
        };
        group(magnitude as u64, separator)
    } else {
        let text = format!("{magnitude:.6}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    Some(format!("{sign}{body}"))
}

fn group(value: u64, separator: Option<char>) -> String {
    let digits = value.to_string();
    let Some(separator) = separator else {
        return digits;
    };
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, c) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// Whether a captured output line reads like a warning or an error, so it is
/// drawn in the warning colour.
pub fn is_alarming(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    ["warn", "error", "fail", "panic", "dropped", "exception", "fatal", "timeout"].iter().any(|word| lower.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(duration(Duration::from_micros(400)), "0ms");
        assert_eq!(duration(Duration::from_millis(12)), "12ms");
        assert_eq!(duration(Duration::from_millis(4_830)), "4.8s");
        assert_eq!(duration(Duration::from_secs(65)), "1m 05s");
        assert_eq!(duration(Duration::from_millis(600)), "600ms");
        assert_eq!(duration(Duration::from_secs(12)), "12.0s");
        assert_eq!(duration(Duration::from_secs(180)), "3m 00s");
        assert_eq!(duration(Duration::from_secs(3659)), "60m 59s");
    }

    #[test]
    fn deltas_follow_the_values_grouping() {
        assert_eq!(delta("9_976", "10_000").as_deref(), Some("\u{2212}24"));
        assert_eq!(delta("12_000", "10_000").as_deref(), Some("+2_000"));
        assert_eq!(delta("2.5", "2").as_deref(), Some("+0.5"));
        assert_eq!(delta("9976u32", "10000u32").as_deref(), Some("\u{2212}24"));
        assert_eq!(delta("0x10", "0x0f").as_deref(), Some("+1"));
        assert_eq!(delta("\"a\"", "\"b\""), None);
        assert_eq!(delta("3", "3"), None);
        assert_eq!(delta("[1, 2]", "[1, 3]"), None);
    }

    #[test]
    fn first_lines() {
        assert_eq!(first_line("\n  boom  \nmore"), "boom");
        assert_eq!(first_line(""), "");
    }
}
