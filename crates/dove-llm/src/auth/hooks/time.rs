//! UTC calendar math for credential expiries and AWS signatures (RFC 3339
//! parsing, Unix ms to civil time), without a date crate.

/// Unix ms of an RFC 3339 / ISO 8601 time (`2026-11-13T10:00:00Z`,
/// optional fraction or offset).
pub(crate) fn rfc3339_ms(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, time) = text.split_once(['T', 't', ' '])?;
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let (clock, offset_secs) = match time.find(['Z', 'z', '+', '-']) {
        Some(at) => {
            let (clock, zone) = time.split_at(at);
            let offset = match zone.chars().next()? {
                'Z' | 'z' => 0,
                sign => {
                    let zone = &zone[1..];
                    let (hours, minutes) = zone.split_once(':').unwrap_or_else(|| zone.split_at(2.min(zone.len())));
                    let seconds = hours.parse::<i64>().ok()? * 3600 + minutes.parse::<i64>().unwrap_or(0) * 60;
                    if sign == '-' { -seconds } else { seconds }
                }
            };
            (clock, offset)
        }
        None => (time, 0),
    };
    let mut clock = clock.split(':');
    let (hour, minute) = (clock.next()?.parse::<i64>().ok()?, clock.next()?.parse::<i64>().ok()?);
    let seconds: f64 = clock.next().unwrap_or("0").parse().ok()?;
    let secs = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 - offset_secs;
    Some(secs * 1000 + (seconds * 1000.0).round() as i64)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `(year, month, day, hour, minute, second)` in UTC of Unix ms.
pub(crate) fn utc_parts(ms: i64) -> (i64, i64, i64, i64, i64, i64) {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_round_trips_through_utc_parts() {
        assert_eq!(rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(rfc3339_ms("2026-11-13T10:00:00.500Z"), Some(1_794_564_000_500));
        assert_eq!(rfc3339_ms("2026-11-13T12:00:00+02:00"), Some(1_794_564_000_000));
        assert_eq!(rfc3339_ms("2026-11-13T05:00:00-0500"), Some(1_794_564_000_000));
        assert_eq!(rfc3339_ms("garbage"), None);
        assert_eq!(utc_parts(1_794_564_000_500), (2026, 11, 13, 10, 0, 0));
        assert_eq!(utc_parts(951_782_400_000), (2000, 2, 29, 0, 0, 0));
    }
}
