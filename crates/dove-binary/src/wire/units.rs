//! Sizes as the Binary suite writes them, the one helper every view uses:
//! decimal thousands, as the design writes a file's size (360,448 bytes
//! are `360 KB`, a 7.8 MB library `7.8 MB`).

/// `512 bytes`, `1.5 KB`, `18.4 MB`, `360 KB`: one decimal below a
/// hundred, unless it rounds to a whole number.
pub fn size_label(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1000.;
    let mut unit = 0;
    while value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1000.;
        unit += 1;
    }
    let tenths = (value * 10.).round();
    if tenths < 1000. && tenths % 10. != 0. {
        format!("{:.1} {}", tenths / 10., UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// A type's size (B4's `536 B`, `4 B`): bytes as `B` below a thousand,
/// else as [`size_label`].
pub fn type_size_label(bytes: u64) -> String {
    if bytes < 1000 { format!("{bytes} B") } else { size_label(bytes) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_as_the_design_writes_them() {
        assert_eq!(size_label(512), "512 bytes");
        assert_eq!(size_label(360_448), "360 KB");
        assert_eq!(size_label(1_500), "1.5 KB");
        assert_eq!(size_label(7_800_000), "7.8 MB");
        assert_eq!(size_label(18_420_000), "18.4 MB");
        assert_eq!(size_label(41_020_000), "41 MB");
        assert_eq!(size_label(9_999_999), "10 MB");
        assert_eq!(size_label(999_600), "1 MB");
        assert_eq!(type_size_label(536), "536 B");
        assert_eq!(type_size_label(4_096), "4.1 KB");
    }
}
