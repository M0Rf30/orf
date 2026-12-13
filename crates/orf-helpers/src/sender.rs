// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The now-playing sender's decisions, after Nicotine+'s `now_playing_sender` plugin.

use std::time::Duration;

use orf_core::settings::NowPlayingSource;

use crate::now_playing::Track;

/// How often the track is looked up: quickly where it is a local call, slowly where it is a
/// web request.
#[must_use]
pub fn poll_interval(source: NowPlayingSource) -> Duration {
    match source {
        NowPlayingSource::Mpris | NowPlayingSource::Command => Duration::from_secs(5),
        NowPlayingSource::Listenbrainz | NowPlayingSource::Lastfm | NowPlayingSource::Librefm => {
            Duration::from_secs(30)
        }
    }
}

/// What tells one track from the next: the file, else the text.
#[must_use]
pub fn identity(track: &Track) -> String {
    if track.filename.is_empty() {
        track.nowplaying.clone()
    } else {
        track.filename.clone()
    }
}

/// Follows the track and says when a new one has started.
#[derive(Debug, Default)]
pub struct Tracker {
    /// `None` until the first observation.
    last: Option<Option<String>>,
}

impl Tracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes what is playing now (`None`: nothing). True when it is a track to announce: the
    /// first observation only sets the baseline, and stopping makes the same track announce
    /// again when it is started anew.
    pub fn observe(&mut self, now: Option<&Track>) -> bool {
        let now = now.map(identity).filter(|identity| !identity.is_empty());
        let changed = match &self.last {
            None => false,
            Some(last) => now.is_some() && *last != now,
        };
        self.last = Some(now);
        changed
    }
}

/// Which of the `rooms` to say it in: those joined, once each, in the order configured.
#[must_use]
pub fn rooms_to_say<'a>(rooms: &'a [String], joined: &[String]) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for room in rooms {
        if joined.contains(room) && !out.contains(&room.as_str()) {
            out.push(room);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(file: &str, text: &str) -> Track {
        Track {
            filename: file.into(),
            nowplaying: text.into(),
            ..Track::default()
        }
    }

    #[test]
    fn the_first_track_is_a_baseline() {
        let mut tracker = Tracker::new();
        assert!(!tracker.observe(Some(&track("a", "A"))));
        assert!(!tracker.observe(Some(&track("a", "A"))));
    }

    #[test]
    fn a_new_track_is_announced_once() {
        let mut tracker = Tracker::new();
        tracker.observe(Some(&track("a", "A")));
        assert!(tracker.observe(Some(&track("b", "B"))));
        assert!(!tracker.observe(Some(&track("b", "B"))));
    }

    #[test]
    fn identity_is_the_file_else_the_text() {
        let mut tracker = Tracker::new();
        tracker.observe(Some(&track("", "A - B")));
        assert!(!tracker.observe(Some(&track("", "A - B"))));
        assert!(tracker.observe(Some(&track("", "C - D"))));
        // The title changing under one file is not a new track.
        tracker.observe(Some(&track("f", "x")));
        assert!(!tracker.observe(Some(&track("f", "y"))));
    }

    #[test]
    fn stopping_is_not_announced_but_starting_again_is() {
        let mut tracker = Tracker::new();
        tracker.observe(Some(&track("a", "A")));
        assert!(!tracker.observe(None));
        assert!(tracker.observe(Some(&track("a", "A"))));
    }

    #[test]
    fn nothing_playing_at_the_start_is_a_baseline_too() {
        let mut tracker = Tracker::new();
        assert!(!tracker.observe(None));
        assert!(tracker.observe(Some(&track("a", "A"))));
    }

    #[test]
    fn an_empty_identity_is_nothing() {
        let mut tracker = Tracker::new();
        tracker.observe(Some(&track("a", "A")));
        assert!(!tracker.observe(Some(&track("", ""))));
    }

    #[test]
    fn only_joined_rooms_are_addressed() {
        let rooms = vec![
            "a".to_owned(),
            "b".to_owned(),
            "a".to_owned(),
            "c".to_owned(),
        ];
        let joined = vec!["c".to_owned(), "a".to_owned()];
        assert_eq!(rooms_to_say(&rooms, &joined), ["a", "c"]);
        assert!(rooms_to_say(&rooms, &[]).is_empty());
    }

    #[test]
    fn web_sources_poll_slower() {
        assert_eq!(
            poll_interval(NowPlayingSource::Mpris),
            Duration::from_secs(5)
        );
        assert_eq!(
            poll_interval(NowPlayingSource::Lastfm),
            Duration::from_secs(30)
        );
    }
}
