//! 時刻の表示。外部クレートを使わず、相対表記と UTC の日付だけを扱う。

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// 「3 hours ago」のような相対表記。30 日以上前は日付にする。
pub fn ago(now: i64, then: i64) -> String {
    let seconds = (now - then).max(0);
    let plural = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match seconds {
        0..60 => "just now".to_string(),
        60..3600 => plural(seconds / 60, "minute"),
        3600..86_400 => plural(seconds / 3600, "hour"),
        86_400..2_592_000 => plural(seconds / 86_400, "day"),
        _ => format!("on {}", date(then)),
    }
}

/// UNIX 時刻を UTC の `YYYY-MM-DD` にする。
pub fn date(timestamp: i64) -> String {
    // Howard Hinnant の days_from_civil の逆算。
    let days = timestamp.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative() {
        let now = 1_800_000_000;
        assert_eq!(ago(now, now), "just now");
        assert_eq!(ago(now, now - 59), "just now");
        assert_eq!(ago(now, now - 60), "1 minute ago");
        assert_eq!(ago(now, now - 3599), "59 minutes ago");
        assert_eq!(ago(now, now - 3600), "1 hour ago");
        assert_eq!(ago(now, now - 86_400 * 2), "2 days ago");
        assert_eq!(ago(now, now - 86_400 * 29), "29 days ago");
        assert_eq!(ago(now, now - 86_400 * 30), format!("on {}", date(now - 86_400 * 30)));
        // 時計のずれで未来になっても壊れない。
        assert_eq!(ago(now, now + 500), "just now");
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(86_399), "1970-01-01");
        assert_eq!(date(86_400), "1970-01-02");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_709_251_199), "2024-02-29");
        assert_eq!(date(1_709_251_200), "2024-03-01");
        assert_eq!(date(1_796_342_400), "2026-12-04");
        assert_eq!(date(-1), "1969-12-31");
    }
}
