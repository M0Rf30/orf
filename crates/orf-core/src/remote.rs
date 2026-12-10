// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the daemon asks of the Soulseek session beyond searching and transferring: who is in
//! a room, what a peer says about itself, one folder of a peer's shares. The protocol library
//! answers these asynchronously and keeps the answer on the client; each call here asks, then
//! waits for the answer to land.

use std::time::{Duration, Instant};

use orf_api::SharedFile;
use orf_api::v1::{
    Presence, RemoteDirectory, RoomSummary, RoomTickerInfo, UserProfile, UserStatus,
};
use soulseek_rs::SharedDirectory;

use crate::engine::Engine;
use crate::error::{Error, Result};

/// How often the library's answer is looked for.
const POLL: Duration = Duration::from_millis(50);

impl Engine {
    /// Asks the server for the public rooms; the list is [`Engine::room_list`] shortly after.
    pub fn request_room_list(&self) -> Result<()> {
        Ok(self.client()?.request_room_list()?)
    }

    /// The public rooms the server last listed.
    pub fn room_list(&self) -> Result<Vec<RoomSummary>> {
        Ok(self
            .client()?
            .room_list()
            .into_iter()
            .map(|room| RoomSummary {
                name: room.name,
                users: room.user_count,
                private: false,
            })
            .collect())
    }

    /// The private rooms we belong to.
    pub fn private_rooms(&self) -> Result<Vec<String>> {
        Ok(self.client()?.private_rooms())
    }

    /// Who is in `room` (empty for a room we have not joined).
    pub fn room_members(&self, room: &str) -> Result<Vec<String>> {
        Ok(self.client()?.room_members(room))
    }

    /// The tickers of `room`.
    pub fn room_tickers(&self, room: &str) -> Result<Vec<RoomTickerInfo>> {
        Ok(self
            .client()?
            .room_tickers(room)
            .into_iter()
            .map(|ticker| RoomTickerInfo {
                user: ticker.username,
                text: ticker.ticker,
            })
            .collect())
    }

    /// Sets our ticker in `room`; an empty text clears it.
    pub fn set_room_ticker(&self, room: &str, text: &str) -> Result<()> {
        Ok(self.client()?.set_room_ticker(room, text)?)
    }

    /// Adds `user` to a private room we own or operate.
    pub fn add_room_member(&self, room: &str, user: &str) -> Result<()> {
        Ok(self.client()?.add_room_member(room, user)?)
    }

    /// Sets whether we show as away.
    pub fn set_away(&self, away: bool) -> Result<()> {
        Ok(self.client()?.set_away(away)?)
    }

    /// What the server knows about `user`: presence and share statistics.
    pub async fn user_status(&self, user: &str, timeout: Duration) -> Result<UserStatus> {
        let client = self.client()?;
        client.request_user_info(user)?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(info) = client.user_info(user)
                && let (Some(presence), Some(stats)) = (info.presence, info.stats)
            {
                return Ok(UserStatus {
                    user: user.to_owned(),
                    presence: match presence.status {
                        soulseek_rs::UserStatus::Offline => Presence::Offline,
                        soulseek_rs::UserStatus::Away => Presence::Away,
                        soulseek_rs::UserStatus::Online => Presence::Online,
                    },
                    privileged: presence.privileged,
                    average_speed: Some(stats.average_speed),
                    uploads: None,
                    files: Some(stats.shared_files),
                    directories: Some(stats.shared_folders),
                });
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout(format!(
                    "the server did not answer about {user} within {}s",
                    timeout.as_secs()
                )));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// What `user` says about itself, asked of the peer directly.
    pub async fn peer_profile(&self, user: &str, timeout: Duration) -> Result<UserProfile> {
        let client = self.client()?;
        client.request_peer_info(user)?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(info) = client.peer_info(user) {
                return Ok(UserProfile {
                    description: info.description,
                    has_picture: info.picture_bytes.is_some(),
                    // The peer says whether a slot is free, not how many it has.
                    upload_slots: None,
                    queue_length: info.queue_size,
                    free_slot: info.slots_free,
                });
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout(format!(
                    "{user} did not answer within {}s",
                    timeout.as_secs()
                )));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// One folder of `user`'s shares, `folder` being a path as the peer shows it.
    pub async fn folder_contents(
        &self,
        user: &str,
        folder: &str,
        timeout: Duration,
    ) -> Result<Vec<RemoteDirectory>> {
        let client = self.client()?;
        client.request_folder_contents(user, folder)?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(directories) = client.take_folder_contents(user, folder) {
                return Ok(directories.into_iter().map(directory).collect());
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout(format!(
                    "{user} did not send '{folder}' within {}s",
                    timeout.as_secs()
                )));
            }
            tokio::time::sleep(POLL).await;
        }
    }
}

fn directory(directory: SharedDirectory) -> RemoteDirectory {
    let files = directory
        .files
        .iter()
        .map(|file| SharedFile {
            path: format!("{}\\{}", directory.name, file.name),
            size: file.size,
            bitrate: file.attribute(0),
            duration: file.attribute(1),
            sample_rate: file.attribute(4),
            bit_depth: file.attribute(5),
        })
        .collect();
    RemoteDirectory {
        name: directory.name,
        files,
    }
}
