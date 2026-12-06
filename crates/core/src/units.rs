//! Human-readable sizes, matching the UI (decimal units, like Finder).

pub const MIB: u64 = 1024 * 1024;

/// `500000000` → `"500 MB"`, `1500000000` → `"1.5 GB"`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = bytes as f64;
    let mut i = 0;
    while value >= 1000.0 && i < UNITS.len() - 1 {
        value /= 1000.0;
        i += 1;
    }
    if i == 0 || value >= 100.0 {
        format!("{value:.0} {}", UNITS[i])
    } else {
        format!("{value:.1} {}", UNITS[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_the_ui() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(300_000_000), "300 MB");
        assert_eq!(format_bytes(1_500_000_000), "1.5 GB");
        assert_eq!(format_bytes(7_806_627_840), "7.8 GB");
    }
}
