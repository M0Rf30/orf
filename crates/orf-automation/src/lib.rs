// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! orf's automation: something you want becomes tagged files in your library.
//!
//! A [`want`](orf_core::store::WantRecord) is a MusicBrainz release, a followed MusicBrainz
//! artist (whose new releases become release wants), a followed ListenBrainz or Last.fm user
//! ([`loved`]: each loved track becomes a query want) or free text. For each want a job runs
//! the pipeline, one [`JobStage`](orf_api::v1::JobStage) after the other:
//!
//! 1. **search** with the query templates, under a global search rate limit;
//! 2. **rank** the folders found ([`rank`]);
//! 3. **download** the best folder, falling back to the next on failure or stall;
//! 4. **verify** track count, durations, a full decode, the spectrum of lossless files and AcoustID ([`verify`]);
//! 5. **tag** the files from the MusicBrainz release, cover art included ([`tag`]);
//! 6. **import** them under the library with a Picard naming script ([`tagcore::naming`], [`import`]);
//! 7. **notify** MPD/rmpd and OpenSubsonic servers ([`library`]).
//!
//! Every step is written to the store before it is taken, so a restart resumes jobs where
//! they were. The process that runs the engine (the daemon, or the desktop app with its local
//! engine) implements [`Host`] and starts an [`Automation`].

pub mod convert;
pub mod error;
pub mod host;
pub mod import;
pub mod library;
pub mod loved;
pub mod musicbrainz;
pub mod pipeline;
pub mod rank;
pub mod release;
pub mod replaygain;
pub mod runner;
pub mod tag;
pub mod target;
pub mod verify;

pub use error::{Error, Result};
pub use host::{Event, Host};
pub use release::{Expected, ExpectedTrack};
pub use runner::{Automation, delete_job};
