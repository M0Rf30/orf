// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Numbers and paths as the interface writes them.

/// `12,481`: a count with thousands separators.
#[must_use]
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `31.2 MB`: a size in bytes, with one decimal below 100 of a unit.
#[must_use]
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    let unit_name = UNITS.get(unit).copied().unwrap_or("TB");
    if unit == 0 {
        format!("{n} B")
    } else if value >= 100.0 {
        format!("{value:.0} {unit_name}")
    } else {
        format!("{value:.1} {unit_name}")
    }
}

/// `4.2 MB/s`
#[must_use]
pub fn speed(bytes_per_second: u64) -> String {
    format!("{}/s", bytes(bytes_per_second))
}

/// `4:41` or `1:02:03`: a duration in seconds.
#[must_use]
pub fn duration(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// `1m 20s`, `45 s`: a short wait.
#[must_use]
pub fn eta(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds} s"),
        60..=3599 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

/// The file name of a peer-side path.
#[must_use]
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// The folder of a peer-side path, without the file name (backslash separators kept).
#[must_use]
pub fn folder(path: &str) -> &str {
    path.rsplit_once(['\\', '/']).map_or("", |(dir, _)| dir)
}

/// The last component of a folder path.
#[must_use]
pub fn folder_name(dir: &str) -> &str {
    dir.rsplit(['\\', '/'])
        .find(|part| !part.is_empty())
        .unwrap_or(dir)
}

/// The extension of a file name, upper case: `FLAC`.
#[must_use]
pub fn extension(path: &str) -> String {
    let name = file_name(path);
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_uppercase())
        .unwrap_or_default()
}

/// `16/44.1`: bit depth and sample rate, when known.
#[must_use]
pub fn spec(bit_depth: Option<u32>, sample_rate: Option<u32>) -> Option<String> {
    let rate = sample_rate.map(|hz| {
        let khz = f64::from(hz) / 1000.0;
        if (khz - khz.round()).abs() < 0.001 {
            format!("{khz:.0}")
        } else {
            format!("{khz:.1}")
        }
    });
    match (bit_depth, rate) {
        (Some(bits), Some(rate)) => Some(format!("{bits}/{rate}")),
        (None, Some(rate)) => Some(format!("{rate} kHz")),
        (Some(bits), None) => Some(format!("{bits}-bit")),
        (None, None) => None,
    }
}

/// `slsk://user/Music/Album/track.flac`: the link that names a file on the network.
#[must_use]
pub fn slsk_link(user: &str, path: &str) -> String {
    use std::fmt::Write as _;
    let encode = |text: &str, out: &mut String| {
        for byte in text.bytes() {
            if byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'-' | b'_' | b'.' | b'~' | b'(' | b')' | b'!' | b',' | b'&' | b'+'
                )
            {
                out.push(char::from(byte));
            } else {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    };
    let mut out = String::from("slsk://");
    encode(user, &mut out);
    for part in path.split(['\\', '/']).filter(|p| !p.is_empty()) {
        out.push('/');
        encode(part, &mut out);
    }
    out
}

/// `14:02:31`: the local time of a Unix millisecond timestamp.
#[must_use]
pub fn clock(unix_ms: i64) -> String {
    local(unix_ms.div_euclid(1000), "%H:%M:%S")
}

/// `14:02`: the local time of a Unix second timestamp.
#[must_use]
pub fn hhmm(unix_secs: i64) -> String {
    local(unix_secs, "%H:%M")
}

/// `2026-12-08`: the local date of a Unix second timestamp.
#[must_use]
pub fn date(unix_secs: i64) -> String {
    local(unix_secs, "%Y-%m-%d")
}

fn local(unix_secs: i64, pattern: &str) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_opt(unix_secs, 0)
        .single()
        .map(|time| time.format(pattern).to_string())
        .unwrap_or_default()
}

/// "just now", "4 min ago", "3 h ago", or the date.
#[must_use]
pub fn ago(then: i64, now: i64) -> String {
    let secs = (now - then).max(0);
    match secs {
        0..=59 => crate::t!("ago-now"),
        60..=3599 => crate::t!("ago-minutes", n = secs / 60),
        3600..=86_399 => crate::t!("ago-hours", n = secs / 3600),
        _ => date(then),
    }
}

/// Now, in unix seconds.
#[must_use]
pub fn now_secs() -> i64 {
    chrono::Local::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_runs_read_as_minutes() {
        assert_eq!(ago(100, 130), "just now");
        assert_eq!(ago(0, 4 * 60 + 5), "4 min ago");
        assert_eq!(ago(0, 3 * 3600 + 5), "3 h ago");
    }

    #[test]
    fn counts_get_separators() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(12_481), "12,481");
        assert_eq!(count(1_234_567), "1,234,567");
    }

    #[test]
    fn sizes_use_decimal_units_like_the_mockups() {
        assert_eq!(bytes(31_200_000), "31.2 MB");
        assert_eq!(bytes(412_000_000), "412 MB");
        assert_eq!(bytes(999), "999 B");
        assert_eq!(speed(4_200_000), "4.2 MB/s");
    }

    #[test]
    fn durations_and_waits() {
        assert_eq!(duration(281), "4:41");
        assert_eq!(duration(3723), "1:02:03");
        assert_eq!(eta(45), "45 s");
        assert_eq!(eta(80), "1m 20s");
    }

    #[test]
    fn paths_split_on_either_separator() {
        let p = "Music\\Tortoise\\1994 - Tortoise\\01 Magnet.flac";
        assert_eq!(file_name(p), "01 Magnet.flac");
        assert_eq!(folder(p), "Music\\Tortoise\\1994 - Tortoise");
        assert_eq!(folder_name(folder(p)), "1994 - Tortoise");
        assert_eq!(extension(p), "FLAC");
        assert_eq!(folder("loose.mp3"), "");
    }

    #[test]
    fn links_escape_what_a_url_cannot_hold() {
        assert_eq!(
            slsk_link("velvet_ferry", "Music\\Post Rock\\01 Magnet.flac"),
            "slsk://velvet_ferry/Music/Post%20Rock/01%20Magnet.flac"
        );
    }

    #[test]
    fn audio_specs() {
        assert_eq!(spec(Some(16), Some(44_100)).as_deref(), Some("16/44.1"));
        assert_eq!(spec(Some(24), Some(96_000)).as_deref(), Some("24/96"));
        assert_eq!(spec(None, None), None);
    }
}
