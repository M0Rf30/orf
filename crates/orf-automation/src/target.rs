// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a want's target is: its normal form, and the title, artist and date the services know
//! it by. Shared by the API and the command line, which add wants the same way.

use orf_api::v1::WantKind;
use orf_core::settings::AutomationSettings;

use crate::loved::{self, Service};
use crate::pipeline::blocking;
use crate::{Error, Result, musicbrainz};

/// The title, artist and date a want shows.
pub struct Description {
    pub title: String,
    pub artist: String,
    pub date: String,
}

/// The stored form of `input` as a target of `kind`: a query with its spaces collapsed, a
/// feed's user name trimmed, a MusicBrainz id lowercased out of an id or URL
/// (`Error::Invalid` when it is none of that).
pub fn normalize(kind: WantKind, input: &str) -> Result<String> {
    match kind {
        WantKind::Query => {
            let text = input.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                return Err(Error::Invalid("a query want needs some text".to_owned()));
            }
            Ok(text)
        }
        WantKind::ListenBrainz | WantKind::LastFm => {
            let user = input.trim();
            if user.is_empty() {
                return Err(Error::Invalid("a feed needs a user name".to_owned()));
            }
            Ok(user.to_owned())
        }
        WantKind::Release | WantKind::Artist => musicbrainz::parse_mbid(input).ok_or_else(|| {
            Error::Invalid(format!(
                "'{}' is not a MusicBrainz {} id or URL",
                input.trim(),
                kind.as_str()
            ))
        }),
    }
}

/// Asks MusicBrainz, ListenBrainz or Last.fm about a normalised `target` (`Error::MusicBrainz`
/// or `Error::Service` when they cannot say). A query needs no lookup.
pub async fn describe(
    kind: WantKind,
    target: &str,
    settings: &AutomationSettings,
) -> Result<Description> {
    let target = target.to_owned();
    Ok(match kind {
        WantKind::Query => Description {
            title: target,
            artist: String::new(),
            date: String::new(),
        },
        WantKind::Release => {
            let settings = settings.clone();
            let (_, expected) = blocking(move || musicbrainz::release(&target, &settings))
                .await?
                .map_err(Error::MusicBrainz)?;
            Description {
                title: expected.album,
                artist: expected.artist,
                date: expected.date,
            }
        }
        WantKind::Artist => {
            let name = blocking(move || musicbrainz::artist_name(&target))
                .await?
                .map_err(Error::MusicBrainz)?;
            Description {
                title: name.clone(),
                artist: name,
                date: String::new(),
            }
        }
        WantKind::ListenBrainz | WantKind::LastFm => {
            // One track is enough to know that the user exists and the key works.
            let (service, label) = if kind == WantKind::ListenBrainz {
                (
                    Service::ListenBrainz(&settings.listenbrainz_url),
                    "ListenBrainz",
                )
            } else {
                (
                    Service::LastFm {
                        url: &settings.lastfm_url,
                        key: &settings.lastfm_api_key,
                    },
                    "Last.fm",
                )
            };
            loved::fetch(service, &target, 1)
                .await
                .map_err(Error::Service)?;
            Description {
                title: target,
                artist: label.to_owned(),
                date: String::new(),
            }
        }
    })
}
