// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What an HTTP answer about a stream needs, whoever serves it: the byte range asked for and
//! the media type of the file.

#[derive(Debug, PartialEq, Eq)]
pub enum Wanted {
    /// The whole file, `200`.
    Whole,
    /// `[first, last]`, both inclusive, `206`.
    Bytes(u64, u64),
    Unsatisfiable,
}

/// A single `bytes=` range of a file of `size` bytes. Several ranges, and anything that is not
/// a byte range, are answered with the whole file, as the specification allows.
pub fn parse_range(header: Option<&str>, size: u64) -> Wanted {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return Wanted::Whole;
    };
    if spec.contains(',') {
        return Wanted::Whole;
    }
    let Some((first, last)) = spec.trim().split_once('-') else {
        return Wanted::Whole;
    };
    if size == 0 {
        return Wanted::Whole;
    }
    let (first, last) = (first.trim(), last.trim());
    if first.is_empty() {
        // The last `n` bytes.
        return match last.parse::<u64>() {
            Ok(0) => Wanted::Unsatisfiable,
            Ok(n) => Wanted::Bytes(size.saturating_sub(n), size - 1),
            Err(_) => Wanted::Whole,
        };
    }
    let Ok(first) = first.parse::<u64>() else {
        return Wanted::Whole;
    };
    let last = if last.is_empty() {
        size - 1
    } else {
        match last.parse::<u64>() {
            Ok(last) => last.min(size - 1),
            Err(_) => return Wanted::Whole,
        }
    };
    if first >= size || first > last {
        Wanted::Unsatisfiable
    } else {
        Wanted::Bytes(first, last)
    }
}

/// The media type a file's extension names.
#[must_use]
pub fn content_type(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map_or("", |(_, e)| e);
    match extension.to_ascii_lowercase().as_str() {
        "flac" => "audio/flac",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "m4a" | "m4b" | "mp4" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" => "audio/wav",
        "aif" | "aiff" => "audio/aiff",
        "wma" => "audio/x-ms-wma",
        "wv" => "audio/x-wavpack",
        "ape" => "audio/x-ape",
        "mpc" => "audio/x-musepack",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_clamped_and_suffixes_count_from_the_end() {
        assert_eq!(parse_range(None, 100), Wanted::Whole);
        assert_eq!(parse_range(Some("bytes=0-"), 100), Wanted::Bytes(0, 99));
        assert_eq!(parse_range(Some("bytes=10-19"), 100), Wanted::Bytes(10, 19));
        assert_eq!(
            parse_range(Some("bytes=90-500"), 100),
            Wanted::Bytes(90, 99)
        );
        assert_eq!(parse_range(Some("bytes=-20"), 100), Wanted::Bytes(80, 99));
        assert_eq!(parse_range(Some("bytes=-500"), 100), Wanted::Bytes(0, 99));
        assert_eq!(parse_range(Some("bytes=100-"), 100), Wanted::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=20-10"), 100), Wanted::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), Wanted::Whole);
        assert_eq!(parse_range(Some("items=0-1"), 100), Wanted::Whole);
    }
}
