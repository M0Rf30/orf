// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! ReplayGain in the pipeline: the loudness verify measures, and the tags tag writes from it.
//! The measuring and the tag formats are tagcore's ([`tagcore::replaygain`]).

use std::sync::Arc;

use tagcore::Metadata;
use tagcore::replaygain::{AlbumLoudness, TrackLoudness, album, apply, is_opus};

use crate::verify::Checked;

/// A file's measured loudness, shared between the copies of a [`Checked`].
#[derive(Clone)]
pub struct Loudness(Arc<TrackLoudness>);

impl Loudness {
    pub(crate) fn new(track: TrackLoudness) -> Self {
        Self(Arc::new(track))
    }
}

impl std::fmt::Debug for Loudness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl PartialEq for Loudness {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// How the gain tags are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayGain {
    /// Replace gain tags a file already has.
    pub overwrite: bool,
}

/// The loudness of all of `files` as one album; `None` unless every file was measured.
pub(crate) fn album_of(files: &[Checked]) -> Option<AlbumLoudness> {
    let tracks: Option<Vec<&TrackLoudness>> = files
        .iter()
        .map(|file| file.loudness.as_ref().map(|loudness| &*loudness.0))
        .collect();
    let tracks = tracks.filter(|tracks| !tracks.is_empty())?;
    album(&tracks)
        .inspect_err(|error| tracing::warn!("album loudness: {error}"))
        .ok()
}

/// Puts `file`'s gain tags in `metadata`; whether it wrote any.
pub(crate) fn apply_gain(
    metadata: &mut Metadata,
    file: &Checked,
    album: Option<&AlbumLoudness>,
    options: ReplayGain,
) -> bool {
    let Some(loudness) = &file.loudness else {
        return false;
    };
    apply(
        metadata,
        &file.metadata,
        is_opus(&file.path),
        &loudness.0,
        album,
        options.overwrite,
    )
}
