//! Sizes and dates as text.

/// Such as `1.5 MB`. Uses powers of 1024, like Explorer.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KB", "MB", "GB", "TB", "PB", "EB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // From here on it would be shown as 1024.
    while value >= 1023.5 {
        value /= 1024.0;
        unit += 1;
    }
    if value < 9.95 { format!("{value:.1} {}", UNITS[unit]) } else { format!("{value:.0} {}", UNITS[unit]) }
}

/// Year, month and day, for days since 1970.
pub(crate) fn date_of(day: i64) -> (i64, i64, i64) {
    // Howard Hinnant's algorithm, with years that begin in March.
    let day = day + 719_468;
    let era = day.div_euclid(146_097);
    let of_era = day.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let (d, m) = (of_year - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    (year + era * 400 + i64::from(m <= 2), m, d)
}

/// Such as `2024-03-31 14:05`, for seconds since 1970.
pub fn date(seconds: i64) -> String {
    let (year, m, d) = date_of(seconds.div_euclid(86_400));
    let minute = seconds.rem_euclid(86_400) / 60;
    format!("{year:04}-{m:02}-{d:02} {:02}:{:02}", minute / 60, minute % 60)
}

/// Such as `Today 14:05`, `31 Mar 14:05` or `31 Mar 2024`, for seconds since 1970 on the same clock as `now`.
pub fn when(seconds: i64, now: i64) -> String {
    let full = date(seconds);
    let (day, time) = full.split_once(' ').unwrap_or((&full, ""));
    match now.div_euclid(86_400) - seconds.div_euclid(86_400) {
        0 => return format!("Today {time}"),
        1 => return format!("Yesterday {time}"),
        _ => {}
    }
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut parts = day.rsplitn(3, '-');
    let (Some(of_month), Some(month), Some(year)) = (parts.next(), parts.next(), parts.next()) else { return full };
    let month = month.parse::<usize>().ok().and_then(|month| MONTHS.get(month.wrapping_sub(1))).unwrap_or(&month);
    let of_month = of_month.trim_start_matches('0');
    if date(now).starts_with(&format!("{year}-")) {
        format!("{of_month} {month} {time}")
    } else {
        format!("{of_month} {month} {year}")
    }
}

/// `1234567` as `1,234,567`.
pub fn count(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        for (bytes, text) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            (10_188, "9.9 KB"),
            (10_240, "10 KB"),
            (1_048_575, "1.0 MB"),
            (5 << 30, "5.0 GB"),
            (u64::MAX, "16 EB"),
        ] {
            assert_eq!(size(bytes), text);
        }
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01 00:00");
        assert_eq!(date(951_825_599), "2000-02-29 11:59");
        assert_eq!(date(1_798_242_295), "2026-12-25 23:44");
        assert_eq!(date(-1), "1969-12-31 23:59");
    }

    #[test]
    fn dates_for_people() {
        // 2026-12-25 23:44
        let now = 1_798_242_295;
        for (ago, text) in [
            (0, "Today 23:44"),
            (23 * 3600, "Today 00:44"),
            (24 * 3600, "Yesterday 23:44"),
            (48 * 3600, "23 Dec 23:44"),
            (300 * 86_400, "28 Feb 23:44"),
            (359 * 86_400, "31 Dec 2025"),
            (now, "1 Jan 1970"),
            // Some files are from the future.
            (-60 * 60, "26 Dec 00:44"),
        ] {
            assert_eq!(when(now - ago, now), text);
        }
    }

    #[test]
    fn counts() {
        assert_eq!([0, 999, 1000, 1_234_567].map(count), ["0", "999", "1,000", "1,234,567"]);
    }
}
