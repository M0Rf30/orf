// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Time as slskd writes it: ISO 8601 UTC instants and .NET `TimeSpan`s.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Seconds since the Unix epoch.
#[must_use]
pub fn now_secs() -> i64 {
    now_ms() / 1000
}

/// Days since 1970-01-01 for a civil date (proleptic Gregorian).
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The civil date of a day count since 1970-01-01.
const fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// `2026-12-07T10:20:30.123Z`: what slskd's JSON holds for a `DateTime`. Trailing zeros of the
/// fraction are dropped, as System.Text.Json does.
#[must_use]
pub fn iso(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let in_day = secs.rem_euclid(86_400);
    let mut out = format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        in_day / 3600,
        in_day % 3600 / 60,
        in_day % 60
    );
    if millis != 0 {
        let fraction = format!("{millis:03}");
        out.push('.');
        out.push_str(fraction.trim_end_matches('0'));
    }
    out.push('Z');
    out
}

/// Reads an RFC 3339 instant (`Z` or a numeric offset), or a bare `YYYY-MM-DD[THH:MM:SS]` taken
/// as UTC. Milliseconds since the epoch.
#[must_use]
pub fn parse_iso(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, rest) = text.split_once(['T', ' ']).unwrap_or((text, ""));
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || !(0..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
    {
        return None;
    }
    let mut seconds = days_from_civil(year, month, day) * 86_400;
    let mut millis = 0;
    let mut offset = 0;
    if !rest.is_empty() {
        let (clock, zone) = match rest.find(['Z', 'z', '+', '-']) {
            Some(at) => rest.split_at(at),
            None => (rest, ""),
        };
        let (hms, fraction) = clock.split_once('.').unwrap_or((clock, ""));
        let mut fields = hms.split(':');
        let hour: i64 = fields.next()?.parse().ok()?;
        let minute: i64 = fields.next().unwrap_or("0").parse().ok()?;
        let second: i64 = fields.next().unwrap_or("0").parse().ok()?;
        if !(0..=24).contains(&hour) || !(0..60).contains(&minute) || !(0..=60).contains(&second) {
            return None;
        }
        seconds += hour * 3600 + minute * 60 + second;
        if !fraction.is_empty() {
            let digits: String = fraction.chars().chain("000".chars()).take(3).collect();
            millis = digits.parse().ok()?;
        }
        if let Some(sign) = zone.chars().next().filter(|c| matches!(c, '+' | '-')) {
            let body = zone.get(1..)?.replace(':', "");
            let hours: i64 = body.get(..2)?.parse().ok()?;
            let minutes: i64 = body.get(2..4).unwrap_or("00").parse().ok()?;
            if !(0..=24).contains(&hours) || !(0..60).contains(&minutes) {
                return None;
            }
            offset = (hours * 3600 + minutes * 60) * if sign == '+' { 1 } else { -1 };
        }
    }
    Some((seconds - offset) * 1000 + millis)
}

/// A .NET `TimeSpan` the way System.Text.Json writes it: `[d.]hh:mm:ss[.fffffff]`.
#[must_use]
pub fn timespan(seconds: f64) -> String {
    let negative = seconds < 0.0;
    let ticks = (seconds.abs() * 10_000_000.0).round();
    // Float to integer is exact here: transfer times stay far below 2^53 ticks.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ticks = ticks as u64;
    let fraction = ticks % 10_000_000;
    let total = ticks / 10_000_000;
    let (days, hours, minutes, secs) = (
        total / 86_400,
        total % 86_400 / 3600,
        total % 3600 / 60,
        total % 60,
    );
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if days > 0 {
        out.push_str(&format!("{days}."));
    }
    out.push_str(&format!("{hours:02}:{minutes:02}:{secs:02}"));
    if fraction > 0 {
        out.push_str(&format!(".{fraction:07}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instant_reads_back_the_way_it_was_written() {
        let ms = 1_796_639_430_123;
        assert_eq!(iso(ms), "2026-12-07T10:30:30.123Z");
        assert_eq!(parse_iso(&iso(ms)), Some(ms));
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_500), "1970-01-01T00:00:01.5Z");
    }

    #[test]
    fn offsets_and_bare_dates_are_read() {
        assert_eq!(parse_iso("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_iso("1970-01-02"), Some(86_400_000));
        assert_eq!(parse_iso("not a date"), None);
        assert_eq!(parse_iso("2026-13-01"), None);
        assert_eq!(parse_iso("9999999999999-01-01"), None);
        assert_eq!(parse_iso("2026-01-01T99999999999999:00:00"), None);
    }

    #[test]
    fn a_timespan_is_written_as_dotnet_does() {
        assert_eq!(timespan(0.0), "00:00:00");
        assert_eq!(timespan(61.5), "00:01:01.5000000");
        assert_eq!(timespan(90_061.0), "1.01:01:01");
    }
}
