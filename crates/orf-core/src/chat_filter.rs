// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The chat helpers, as Nicotine+'s plugins do them: `anti_shout` and `spamfilter` on what
//! arrives, `multipaste` on what goes out. Pure functions over the settings; lengths count
//! characters, not bytes.

use std::borrow::Cow;
use std::collections::HashSet;

use crate::settings::{AntiShoutSettings, HelperSettings, MultipasteSettings, SpamFilterSettings};

/// Nicotine+'s `capitalize`: the first character upper case, the rest lower case; text that
/// looks like a link is left alone.
fn capitalize(sentence: &str) -> Cow<'_, str> {
    if sentence.contains("://") {
        return Cow::Borrowed(sentence);
    }
    let mut chars = sentence.chars();
    let Some(first) = chars.next() else {
        return Cow::Borrowed(sentence);
    };
    let mut out: String = first.to_uppercase().collect();
    out.extend(chars.flat_map(char::to_lowercase));
    Cow::Owned(out)
}

/// A shouted line capitalised like sentences, with ` [as]` after it; `None` when the line is
/// left as it is.
fn anti_shout(text: &str, settings: &AntiShoutSettings) -> Option<String> {
    let lowers = text.chars().filter(|c| c.is_lowercase()).count();
    let uppers = text.chars().filter(|c| c.is_uppercase()).count();
    // Capitals only always shouts; no letters at all never does; else the ratio of capitals to
    // lowercase letters against the limit, in integers: uppers / lowers > percent / 100.
    let shouting = if lowers > 0 {
        uppers.saturating_mul(100) > lowers.saturating_mul(settings.max_caps_percent as usize)
    } else {
        uppers > 0
    };
    if !shouting || text.chars().count() <= settings.min_length as usize {
        return None;
    }
    let converted = text
        .split(". ")
        .map(capitalize)
        .collect::<Vec<_>>()
        .join(". ");
    (converted != text).then(|| converted + " [as]")
}

/// Whether `text` holds one of the unwanted phrases, in any case.
fn has_phrase(text: &str, settings: &SpamFilterSettings) -> bool {
    let lowered = text.to_lowercase();
    settings
        .phrases
        .iter()
        .any(|phrase| lowered.contains(&phrase.to_lowercase()))
}

/// What a private message from `user` is shown as, or `None` when it is dropped.
pub(crate) fn incoming_private<'a>(
    helpers: &HelperSettings,
    user: &str,
    text: &'a str,
) -> Option<Cow<'a, str>> {
    if helpers.spam_filter.enabled && has_phrase(text, &helpers.spam_filter) {
        tracing::info!("Blocked spam from {user}: {text}");
        return None;
    }
    Some(anti_shout_of(helpers, text))
}

/// What a room line from `user` is shown as, or `None` when it is dropped.
pub(crate) fn incoming_room<'a>(
    helpers: &HelperSettings,
    room: &str,
    user: &str,
    text: &'a str,
) -> Option<Cow<'a, str>> {
    let spam = &helpers.spam_filter;
    if spam.enabled {
        let length = text.chars().count();
        if length >= spam.min_length as usize
            && text.chars().collect::<HashSet<_>>().len() < spam.max_diff_characters as usize
        {
            tracing::info!("Filtered ASCII spam from \"{user}\" in room \"{room}\"");
            return None;
        }
        if length > spam.max_length as usize {
            tracing::info!(
                "Filtered really long line ({length} characters) from \"{user}\" in room \"{room}\""
            );
            return None;
        }
        if has_phrase(text, spam) {
            tracing::info!("Blocked spam from {user}: {text}");
            return None;
        }
    }
    Some(anti_shout_of(helpers, text))
}

fn anti_shout_of<'a>(helpers: &HelperSettings, text: &'a str) -> Cow<'a, str> {
    if helpers.anti_shout.enabled
        && let Some(converted) = anti_shout(text, &helpers.anti_shout)
    {
        return Cow::Owned(converted);
    }
    Cow::Borrowed(text)
}

/// The non-empty lines of `text` a message goes out as: the text itself when it has one line or
/// the helper is off, else one message per line, at most `max_lines` of them.
pub(crate) fn outgoing<'a>(
    settings: &MultipasteSettings,
    text: &'a str,
    max_lines: u32,
) -> Vec<&'a str> {
    if !settings.enabled {
        return vec![text];
    }
    let lines: Vec<&str> = text
        .split(['\n', '\r'])
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() < 2 {
        return vec![text];
    }
    if lines.len() > max_lines as usize {
        tracing::info!("Posting {max_lines} of {} lines", lines.len());
    } else {
        tracing::info!("Splitting lines");
    }
    lines.into_iter().take(max_lines as usize).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helpers(f: impl FnOnce(&mut HelperSettings)) -> HelperSettings {
        let mut helpers = HelperSettings::default();
        f(&mut helpers);
        helpers
    }

    fn shout() -> HelperSettings {
        helpers(|h| h.anti_shout.enabled = true)
    }

    fn spam() -> HelperSettings {
        helpers(|h| {
            h.spam_filter.enabled = true;
            h.spam_filter.phrases = vec!["Buy Now".to_owned()];
        })
    }

    fn private(helpers: &HelperSettings, text: &str) -> Option<String> {
        incoming_private(helpers, "amy", text).map(Cow::into_owned)
    }

    fn room(helpers: &HelperSettings, text: &str) -> Option<String> {
        incoming_room(helpers, "lounge", "amy", text).map(Cow::into_owned)
    }

    #[test]
    fn shouting_is_converted_and_marked() {
        assert_eq!(
            private(&shout(), "HELLO EVERYBODY. HOW ARE YOU"),
            Some("Hello everybody. How are you [as]".to_owned())
        );
        assert_eq!(
            room(&shout(), "Hello WORLD THERE"),
            Some("Hello world there [as]".to_owned())
        );
    }

    #[test]
    fn quiet_text_is_untouched() {
        let helpers = shout();
        assert_eq!(room(&helpers, "HI THERE"), Some("HI THERE".to_owned()));
        assert_eq!(
            room(&helpers, "a perfectly normal sentence."),
            Some("a perfectly normal sentence.".to_owned())
        );
        assert_eq!(
            room(&helpers, "1234567890123 !!"),
            Some("1234567890123 !!".to_owned())
        );
        // Already in the converted form: nothing changes, so no marker.
        assert_eq!(
            room(&helpers, "Normal sentence here"),
            Some("Normal sentence here".to_owned())
        );
    }

    #[test]
    fn links_are_left_alone() {
        assert_eq!(
            room(&shout(), "LOOK AT HTTP://EXAMPLE.COM/X"),
            Some("LOOK AT HTTP://EXAMPLE.COM/X".to_owned())
        );
    }

    #[test]
    fn disabled_helpers_change_nothing() {
        let helpers = HelperSettings::default();
        let art = "#".repeat(300);
        assert_eq!(room(&helpers, &art), Some(art.clone()));
        assert_eq!(
            private(&helpers, "SHOUTING LOUDLY NOW"),
            Some("SHOUTING LOUDLY NOW".to_owned())
        );
    }

    #[test]
    fn ascii_art_and_long_lines_are_dropped_in_rooms_only() {
        let helpers = spam();
        assert_eq!(room(&helpers, &"=-".repeat(150)), None);
        assert_eq!(
            private(&helpers, &"=-".repeat(150)).map(|t| t.len()),
            Some(300)
        );
        let long: String = (0..450)
            .map(|n| char::from(b'a' + (n % 26) as u8))
            .collect();
        assert_eq!(room(&helpers, &long), None);
        let short: String = (0..399)
            .map(|n| char::from(b'a' + (n % 26) as u8))
            .collect();
        assert_eq!(room(&helpers, &short), Some(short));
    }

    #[test]
    fn phrases_are_dropped_in_any_case_in_rooms_and_private() {
        let helpers = spam();
        assert_eq!(room(&helpers, "please bUY nOW cheap"), None);
        assert_eq!(private(&helpers, "please bUY nOW cheap"), None);
        assert_eq!(private(&helpers, "buy later"), Some("buy later".to_owned()));
    }

    #[test]
    fn multipaste_splits_and_caps() {
        let on = MultipasteSettings {
            enabled: true,
            max_public_lines: 2,
            max_private_lines: 3,
        };
        assert_eq!(outgoing(&on, "a\n\nb\r\nc\nd", 3), vec!["a", "b", "c"]);
        assert_eq!(outgoing(&on, "one line", 3), vec!["one line"]);
        assert_eq!(outgoing(&on, "one\n", 3), vec!["one\n"]);
        let off = MultipasteSettings::default();
        assert_eq!(outgoing(&off, "a\nb", 3), vec!["a\nb"]);
    }
}
