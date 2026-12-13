// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tasks that run the helpers beside an engine.

use std::sync::Arc;
use std::time::Duration;

use orf_core::settings::{HelperSettings, LeechDetectorSettings, NowPlayingSettings};
use orf_core::store::{ListKind, now};
use orf_core::{Engine, EngineEvent, RoomEvent, Store};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::{JoinHandle, JoinSet};

use crate::leech::{self, Detector, Effect};
use crate::now_playing;
use crate::sender::{self, Tracker};

/// How long a browse to verify a user's shares may take.
const BROWSE_TIMEOUT: Duration = Duration::from_secs(60);

/// What a browse of one user's shares found: files and folders, or why it failed.
type Browses = JoinSet<(String, Result<(u32, u32), String>)>;

/// The running helpers. Dropping it stops them, as [`Helpers::shutdown`] does.
pub struct Helpers {
    tasks: Vec<JoinHandle<()>>,
}

impl Helpers {
    /// Starts the enabled helpers beside `engine`; one that is disabled costs nothing. Call it
    /// inside a tokio runtime. Starting anew with changed settings means dropping the old
    /// [`Helpers`] first.
    ///
    /// `joined_rooms` are the rooms the engine is in already: the engine reports a room only
    /// when it is joined, so the sender cannot learn of the ones joined before it started.
    #[must_use]
    pub fn start(
        engine: &Engine,
        store: Arc<Store>,
        helpers: &HelperSettings,
        now_playing: &NowPlayingSettings,
        joined_rooms: &[String],
    ) -> Self {
        let mut tasks = Vec::new();
        if helpers.now_playing_sender.enabled {
            tasks.push(tokio::spawn(run_sender(
                engine.clone(),
                now_playing.clone(),
                helpers.now_playing_sender.rooms.clone(),
                joined_rooms.to_vec(),
            )));
        }
        if helpers.leech_detector.enabled {
            tasks.push(tokio::spawn(run_leech_detector(
                engine.clone(),
                store,
                helpers.leech_detector.clone(),
            )));
        }
        Self { tasks }
    }

    /// Stops the helpers.
    pub fn shutdown(self) {
        drop(self);
    }
}

impl Drop for Helpers {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn run_sender(
    engine: Engine,
    settings: NowPlayingSettings,
    rooms: Vec<String>,
    mut joined: Vec<String>,
) {
    let mut events = engine.subscribe();
    let mut ticker = tokio::time::interval(sender::poll_interval(settings.source));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut tracker = Tracker::new();
    let mut last_error: Option<String> = None;
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(EngineEvent::Room(RoomEvent::Joined { room, .. })) => {
                    if !joined.contains(&room) {
                        joined.push(room);
                    }
                }
                Ok(EngineEvent::Room(RoomEvent::Left { room })) => joined.retain(|r| *r != room),
                Ok(EngineEvent::Disconnected { .. }) => joined.clear(),
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            },
            _ = ticker.tick() => {
                let track = match now_playing::current(&settings).await {
                    Ok(track) => {
                        last_error = None;
                        track
                    }
                    Err(error) => {
                        // Once per distinct message, not every few seconds.
                        let message = error.to_string();
                        if last_error.as_deref() != Some(message.as_str()) {
                            tracing::debug!("now-playing sender: {message}");
                            last_error = Some(message);
                        }
                        continue;
                    }
                };
                if !tracker.observe(track.as_ref()) {
                    continue;
                }
                let Some(track) = track else { continue };
                let text = now_playing::format(&settings.format, &track);
                if text.is_empty() {
                    continue;
                }
                for room in sender::rooms_to_say(&rooms, &joined) {
                    if let Err(error) = engine.say_in_room(room, &text) {
                        tracing::debug!("now-playing sender: could not say it in {room}: {error}");
                    }
                }
            }
        }
    }
}

async fn run_leech_detector(engine: Engine, store: Arc<Store>, settings: LeechDetectorSettings) {
    let mut events = engine.subscribe();
    let mut detector = Detector::new(settings);
    let mut browses = Browses::new();
    loop {
        let effects = tokio::select! {
            event = events.recv() => match event {
                Ok(EngineEvent::Upload(update)) => match update.state {
                    orf_core::api::UploadState::Queued { .. } => {
                        detector.on_upload_queued(&update.user)
                    }
                    orf_core::api::UploadState::Completed => {
                        detector.on_upload_finished(&update.user)
                    }
                    _ => Vec::new(),
                },
                Ok(EngineEvent::UserStats { user, files, folders, .. }) => {
                    let (buddy, messaged) = standing(&store, &user);
                    detector.on_stats(&user, files, folders, buddy, messaged)
                }
                Ok(_) | Err(RecvError::Lagged(_)) => Vec::new(),
                Err(RecvError::Closed) => return,
            },
            Some(done) = browses.join_next(), if !browses.is_empty() => match done {
                Ok((user, Ok((files, folders)))) => {
                    let (buddy, messaged) = standing(&store, &user);
                    detector.on_shares(&user, files, folders, buddy, messaged)
                }
                Ok((user, Err(reason))) => detector.on_shares_failed(&user, &reason),
                Err(_) => Vec::new(),
            },
        };
        for effect in effects {
            apply(&engine, &store, &mut browses, effect);
        }
    }
}

/// Whether `user` is a buddy, and whether the detector messaged them before.
fn standing(store: &Store, user: &str) -> (bool, bool) {
    let buddy = store
        .user(user)
        .ok()
        .flatten()
        .is_some_and(|entry| entry.buddy);
    let messaged = store
        .list_entries(ListKind::MessagedLeechers)
        .is_ok_and(|entries| entries.iter().any(|entry| entry.value == user));
    (buddy, messaged)
}

fn apply(engine: &Engine, store: &Arc<Store>, browses: &mut Browses, effect: Effect) {
    match effect {
        Effect::RequestStats(user) => {
            if let Err(error) = engine.watch_user(&user) {
                tracing::debug!("leech detector: could not ask for the stats of {user}: {error}");
            }
        }
        Effect::BrowseShares(user) => {
            let engine = engine.clone();
            browses.spawn(async move {
                let result = engine
                    .browse(&user, BROWSE_TIMEOUT)
                    .await
                    .map(|listing| {
                        leech::count_shares(listing.files.iter().map(|file| file.path.as_str()))
                    })
                    .map_err(|error| error.to_string());
                (user, result)
            });
        }
        Effect::Forget(user) => {
            if let Err(error) = store.remove_list_entry(ListKind::MessagedLeechers, &user) {
                tracing::warn!("leech detector: could not update the messaged leechers: {error}");
            }
        }
        Effect::Remember(user) => {
            if let Err(error) = store.add_list_entry(ListKind::MessagedLeechers, &user, "", now()) {
                tracing::warn!("leech detector: could not update the messaged leechers: {error}");
            }
        }
        Effect::Message { user, text } => {
            if let Err(error) = engine.send_private_message(&user, &text) {
                tracing::warn!("leech detector: could not message {user}: {error}");
            }
        }
        Effect::Log(text) => tracing::info!("leech detector: {text}"),
    }
}
