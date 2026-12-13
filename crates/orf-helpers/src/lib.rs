// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! orf's built-in helpers: the replacements for the Nicotine+ plugins that need the engine
//! running beside them.
//!
//! - [`now_playing`] finds out what is playing (MPRIS, ListenBrainz, Last.fm, Libre.fm or a
//!   command) and formats it with Nicotine+'s placeholders.
//! - The now-playing sender says each new track in the rooms of `[helpers.now_playing_sender]`.
//! - The leech detector messages the users who download from us without sharing enough.
//!
//! [`Helpers::start`] runs the enabled ones as tasks next to an [`orf_core::Engine`], inside a
//! tokio runtime; [`Helpers::shutdown`] or dropping it stops them. Their decisions live in
//! plain state machines ([`leech::Detector`], [`sender::Tracker`]) that the tasks only feed.
//! Auto-browse is not here: it belongs to the UI.

pub mod leech;
pub mod now_playing;
mod runtime;
pub mod sender;

pub use runtime::Helpers;
