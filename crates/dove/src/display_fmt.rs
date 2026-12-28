//! Human-readable labels shared by the app's presentation surfaces.

use std::{fmt, time::Duration};

use chrono::{DateTime, NaiveDateTime, Offset as _, TimeDelta, TimeZone};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;
const MONTH: u64 = 30 * DAY;
const TWO_DAYS: u64 = 2 * DAY;
const TWO_WEEKS: u64 = 2 * WEEK;
const TWO_MONTHS: u64 = 2 * MONTH;

/// An age between signed Unix timestamps, including the full `i64` range.
pub fn seconds_since(then: i64, now: i64) -> Duration {
    Duration::from_secs(if now >= then { now.abs_diff(then) } else { 0 })
}

/// Like [`seconds_since`], for timestamps stored in milliseconds.
pub fn millis_since(then: i64, now: i64) -> Duration {
    Duration::from_millis(if now >= then { now.abs_diff(then) } else { 0 })
}

/// Project recency in prose: `5 min ago`, `2 h ago`, `yesterday`, `3 days ago`.
pub fn ago(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        ..MINUTE => "just now".into(),
        MINUTE..HOUR => format!("{} min ago", secs / MINUTE),
        HOUR..DAY => format!("{} h ago", secs / HOUR),
        DAY..TWO_DAYS => "yesterday".into(),
        TWO_DAYS..TWO_WEEKS => format!("{} days ago", secs / DAY),
        TWO_WEEKS..TWO_MONTHS => format!("{} weeks ago", secs / WEEK),
        _ => format!("{} months ago", secs / MONTH),
    }
}

/// Project picker recency: `5m ago`, `1d ago`, `2w ago`, `2mo ago`.
pub fn picker_age(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < TWO_WEEKS {
        compact_ago(elapsed)
    } else if secs < TWO_MONTHS {
        format!("{}w ago", secs / WEEK)
    } else {
        format!("{}mo ago", secs / MONTH)
    }
}

/// `now` for the first five seconds, then `8s`, `2m`, `3h`, `2d`.
pub fn short_ago(elapsed: Duration) -> String {
    if elapsed.as_secs() < 5 { "now".into() } else { compact_age(elapsed.as_secs(), "") }
}

/// `now` for the first minute, then `2m`, `3h`, `2d`.
pub fn minute_age(elapsed: Duration) -> String {
    if elapsed.as_secs() < MINUTE { "now".into() } else { compact_age(elapsed.as_secs(), "") }
}

/// `just now` for the first minute, then `2m ago`, `3h ago`, `2d ago`.
pub fn compact_ago(elapsed: Duration) -> String {
    if elapsed.as_secs() < MINUTE { "just now".into() } else { compact_age(elapsed.as_secs(), " ago") }
}

fn compact_age(secs: u64, suffix: &str) -> String {
    match secs {
        ..MINUTE => format!("{secs}s{suffix}"),
        MINUTE..HOUR => format!("{}m{suffix}", secs / MINUTE),
        HOUR..DAY => format!("{}h{suffix}", secs / HOUR),
        _ => format!("{}d{suffix}", secs / DAY),
    }
}

fn local_time<Tz: TimeZone>(at: &DateTime<Tz>) -> NaiveDateTime {
    // A valid UTC timestamp at a Chrono bound can have a local offset that
    // takes it outside the representable naive date range.
    let utc = at.naive_utc();
    let offset = at.offset().fix();
    utc.checked_add_offset(offset).unwrap_or_else(|| if offset.local_minus_utc() < 0 { NaiveDateTime::MIN } else { NaiveDateTime::MAX })
}

pub fn calendar_days_between<Tz: TimeZone>(at: &DateTime<Tz>, now: &DateTime<Tz>) -> i64 {
    (local_time(now).date() - local_time(at).date()).num_days().max(0)
}

/// Calendar days back, saturating at the earliest representable local date.
pub fn calendar_days_ago<Tz: TimeZone>(now: &DateTime<Tz>, elapsed: Duration) -> i64 {
    let then = TimeDelta::from_std(elapsed).ok().and_then(|delta| now.clone().checked_sub_signed(delta));
    then.as_ref().map_or_else(|| (local_time(now).date() - NaiveDateTime::MIN.date()).num_days(), |then| calendar_days_between(then, now))
}

/// `now`, `2 min`, `3 h` today; `16:16` yesterday; `Mar 3` before that.
pub fn notification_time<Tz: TimeZone>(at: DateTime<Tz>, now: DateTime<Tz>) -> String {
    let local = local_time(&at);
    match (local_time(&now).date() - local.date()).num_days() {
        ..=0 => recent_age(now.signed_duration_since(at).to_std().unwrap_or_default(), "now"),
        1 => local.format("%H:%M").to_string(),
        _ => local.format("%b %-d").to_string(),
    }
}

/// `now` (or `just now`), `2 min`, `3 h`: relative time with no day cutoff.
pub fn recent_age(elapsed: Duration, now_label: &str) -> String {
    let secs = elapsed.as_secs();
    match secs {
        ..MINUTE => now_label.into(),
        MINUTE..HOUR => format!("{} min", secs / MINUTE),
        _ => format!("{} h", secs / HOUR),
    }
}

/// `40 s`, `12 min`, `3 h`, `2 d`: a duration in its largest unit.
pub fn coarse_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        ..MINUTE => format!("{secs} s"),
        MINUTE..DAY => recent_age(elapsed, "now"),
        _ => format!("{} d", secs / DAY),
    }
}

/// Minute-and-second timer, e.g. `0:07` or `65:00`.
pub fn minute_clock(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    format!("{}:{:02}", secs / MINUTE, secs % MINUTE)
}

/// Compact elapsed clock: `58s`, `4m12s`, `1h05m`.
pub fn format_elapsed(elapsed: Duration) -> String {
    elapsed_clock(elapsed, "")
}

/// Spaced elapsed clock: `58s`, `4m 12s`, `1h 05m`.
pub fn format_spaced_elapsed(elapsed: Duration) -> String {
    elapsed_clock(elapsed, " ")
}

fn elapsed_clock(elapsed: Duration, gap: &str) -> String {
    let secs = elapsed.as_secs();
    match secs {
        ..MINUTE => format!("{secs}s"),
        MINUTE..HOUR => format!("{}m{gap}{:02}s", secs / MINUTE, secs % MINUTE),
        _ => format!("{}h{gap}{:02}m", secs / HOUR, secs % HOUR / MINUTE),
    }
}

/// A thought or step: `<0.1s`, `0.4s`, `4s`, `1m 15s`.
pub fn format_precise_elapsed(took: Duration) -> String {
    let secs = took.as_secs_f64();
    if took < Duration::from_millis(50) {
        "<0.1s".into()
    } else if secs < 9.95 && took.subsec_nanos() != 0 {
        format!("{secs:.1}s")
    } else if secs < 59.5 {
        format!("{}s", secs.round() as u64)
    } else {
        let secs = secs.round() as u64;
        match secs % MINUTE {
            0 => format!("{}m", secs / MINUTE),
            rest => format!("{}m {rest}s", secs / MINUTE),
        }
    }
}

/// Fixed-cent costs; half cents round away from zero, with no negative zero.
/// This can be interpolated directly without allocating a temporary label.
pub struct Cost(pub f64);

impl fmt::Display for Cost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cents = (self.0 * 100.).round();
        let rounded = if cents == 0. {
            0.
        } else if cents.is_finite() {
            cents / 100.
        } else {
            self.0
        };
        write!(f, "${rounded:.2}")
    }
}

pub fn format_cost(usd: f64) -> String {
    Cost(usd).to_string()
}

/// `860`, `86k`, `1.1M`, truncating thousands as session summaries do.
pub fn format_tokens(tokens: u64) -> String {
    tokens_with_thousands_bias(tokens, 0)
}

/// `950`, `7k`, `1.2M`, rounding thousands as context usage does.
pub fn format_rounded_tokens(tokens: u64) -> String {
    tokens_with_thousands_bias(tokens, 500)
}

fn tokens_with_thousands_bias(tokens: u64, bias: u64) -> String {
    match tokens {
        ..1_000 => tokens.to_string(),
        1_000..1_000_000 => format!("{}k", (tokens + bias) / 1_000),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_transitions_preserve_project_wording() {
        assert_eq!(short_ago(Duration::from_secs(4)), "now");
        assert_eq!(short_ago(Duration::from_secs(5)), "5s");
        assert_eq!(ago(Duration::from_secs(59)), "just now");
        assert_eq!(ago(Duration::from_secs(60)), "1 min ago");
        assert_eq!(ago(Duration::from_secs(DAY)), "yesterday");
        assert_eq!(picker_age(Duration::from_secs(DAY)), "1d ago");
        assert_eq!(picker_age(Duration::from_secs(14 * DAY)), "2w ago");
        assert_eq!(ago(Duration::from_secs(60 * DAY)), "2 months ago");
    }

    #[test]
    fn notification_labels_follow_local_midnights_across_dst() {
        let at = |text| DateTime::parse_from_rfc3339(text).unwrap();
        let now = at("2026-03-09T00:01:00-04:00");
        assert_eq!(notification_time(at("2026-03-08T00:03:00-05:00"), now), "00:03");
        assert_eq!(notification_time(at("2026-03-07T23:59:00-05:00"), now), "Mar 7");
    }

    #[test]
    fn formats_elapsed_like_the_design() {
        assert_eq!(format_elapsed(Duration::from_secs(58)), "58s");
        assert_eq!(format_elapsed(Duration::from_secs(252)), "4m12s");
        assert_eq!(format_elapsed(Duration::from_secs(3900)), "1h05m");
        assert_eq!(minute_clock(Duration::from_millis(7_400)), "0:07");
        assert_eq!(minute_clock(Duration::from_secs(102)), "1:42");
        assert_eq!(minute_clock(Duration::from_secs(3900)), "65:00");
    }

    #[test]
    fn formats_tokens_and_cost() {
        assert_eq!(format_tokens(860), "860");
        assert_eq!(format_tokens(86_900), "86k");
        assert_eq!(format_rounded_tokens(86_900), "87k");
        assert_eq!(format_tokens(1_120_000), "1.1M");
        assert_eq!(format_cost(2.314), "$2.31");
        assert_eq!(format_cost(-0.0), "$0.00");
        assert_eq!(format_cost(-0.001), "$0.00");
    }
}
