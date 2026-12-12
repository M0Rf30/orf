// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a job expects to find: the tracks of a MusicBrainz release, or nothing in particular
//! for a query want.

use std::time::Duration;

/// What a job looks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Expected {
    /// The release title; empty for a query want.
    pub album: String,
    /// The release's artist credit; empty for a query want.
    pub artist: String,
    /// The release date as MusicBrainz has it; empty when unknown.
    pub date: String,
    /// The release's tracks in medium order then position; empty for a query want, which
    /// takes any folder of audio files.
    pub tracks: Vec<ExpectedTrack>,
}

/// One track of the release.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExpectedTrack {
    pub title: String,
    /// The position on its medium, from 1.
    pub number: u32,
    /// The medium, from 1.
    pub disc: u32,
    pub length: Option<Duration>,
    /// The MusicBrainz recording, checked against AcoustID.
    pub recording_id: Option<String>,
}

impl Expected {
    /// From a release tagcore loaded: album-level tags and each track's.
    #[must_use]
    pub fn from_release(release: &tagcore::Release) -> Self {
        let album = &release.metadata;
        let text = |metadata: &tagcore::Metadata, key: &str| {
            metadata.get(key).unwrap_or_default().trim().to_owned()
        };
        let position = |metadata: &tagcore::Metadata, key: &str| {
            metadata
                .get(key)
                .and_then(|value| tagcore::metadata::split_position(value).0)
                .unwrap_or(1)
        };
        Self {
            album: text(album, "album"),
            artist: text(album, "albumartist"),
            date: text(album, "date"),
            tracks: release
                .tracks
                .iter()
                .map(|track| ExpectedTrack {
                    title: text(&track.metadata, "title"),
                    number: position(&track.metadata, "tracknumber"),
                    disc: position(&track.metadata, "discnumber"),
                    length: track.length(),
                    recording_id: track
                        .metadata
                        .get("musicbrainz_recordingid")
                        .map(str::to_owned),
                })
                .collect(),
        }
    }

    /// True for a query want: no release to hold the files against.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.tracks.is_empty()
    }
}
