// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What other users are: their profile, their taste, and the room list.
//!
//! The server and the peers answer these questions some time after they are asked; the calls
//! that return a value wait for the answer up to a timeout, the others only ask and the answer
//! arrives as an [`EngineEvent`](crate::EngineEvent).

use std::time::{Duration, Instant};

use soulseek_rs::{Client, Recommendation, SimilarUser, UserInterests, UserPresence, UserStats};

use crate::engine::Engine;
use crate::error::Result;

/// How often a pending answer is looked for.
const POLL: Duration = Duration::from_millis(60);

/// What the server and the user's own client say about a user.
///
/// A part is `None` when its answer did not come in time (a user who is offline answers nothing
/// themselves; the server still reports presence and statistics).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserProfile {
    pub username: String,
    pub presence: Option<UserPresence>,
    pub stats: Option<UserStats>,
    /// What the user wrote about themselves.
    pub description: Option<String>,
    /// Whether the user's profile has a picture, and its size in bytes.
    pub picture_bytes: Option<usize>,
    pub total_uploads: Option<u32>,
    pub queue_size: Option<u32>,
    pub slots_free: Option<bool>,
    pub likes: Vec<String>,
    pub hates: Vec<String>,
}

/// What the server recommends to us, and the users who share our taste.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recommendations {
    pub recommended: Vec<Recommendation>,
    pub unrecommended: Vec<Recommendation>,
    pub global: Vec<Recommendation>,
    pub similar_users: Vec<SimilarUser>,
}

/// Polls `read` until it has a value or `timeout` has passed.
async fn wait_for<T>(timeout: Duration, mut read: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = read() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(POLL).await;
    }
}

impl Engine {
    /// Looks a user up: presence and statistics from the server, the profile text and upload
    /// state from the user, and their likes and dislikes.
    pub async fn user_profile(&self, user: &str, timeout: Duration) -> Result<UserProfile> {
        let client = self.client()?;
        client.request_user_info(user)?;
        // A user who is offline cannot answer the peer requests; the others do not fail the call.
        let _ = client.request_peer_info(user);
        let _ = client.request_user_interests(user);

        let deadline = Instant::now() + timeout;
        let left = || deadline.saturating_duration_since(Instant::now());
        let server = wait_for(left(), || {
            client.user_info(user).filter(|info| info.is_complete())
        })
        .await
        .or_else(|| client.user_info(user));
        let peer = wait_for(left(), || client.peer_info(user)).await;
        let interests = wait_for(left(), || client.user_interests(user)).await;

        let mut profile = UserProfile {
            username: user.to_owned(),
            ..UserProfile::default()
        };
        if let Some(info) = server {
            profile.presence = info.presence;
            profile.stats = info.stats;
        }
        if let Some(info) = peer {
            profile.description = Some(info.description);
            profile.picture_bytes = info.picture_bytes;
            profile.total_uploads = Some(info.total_uploads);
            profile.queue_size = Some(info.queue_size);
            profile.slots_free = Some(info.slots_free);
        }
        if let Some(interests) = interests {
            profile.likes = interests.likes;
            profile.hates = interests.hates;
        }
        Ok(profile)
    }

    /// What we like and dislike.
    pub fn own_interests(&self) -> Result<UserInterests> {
        Ok(self.client()?.own_interests())
    }

    pub fn add_interest(&self, item: &str) -> Result<()> {
        Ok(self.client()?.add_interest(item)?)
    }

    pub fn remove_interest(&self, item: &str) -> Result<()> {
        Ok(self.client()?.remove_interest(item)?)
    }

    pub fn add_dislike(&self, item: &str) -> Result<()> {
        Ok(self.client()?.add_dislike(item)?)
    }

    pub fn remove_dislike(&self, item: &str) -> Result<()> {
        Ok(self.client()?.remove_dislike(item)?)
    }

    /// Asks the server for recommendations and similar users and waits for the answers.
    pub async fn recommendations(&self, timeout: Duration) -> Result<Recommendations> {
        let client = self.client()?;
        client.request_recommendations()?;
        client.request_global_recommendations()?;
        client.request_similar_users()?;
        let mine = wait_for(timeout, || client.recommendations()).await;
        let global = wait_for(Duration::from_millis(500), || {
            client.global_recommendations()
        })
        .await;
        Ok(collect(&client, mine, global))
    }

    /// Asks the server for the items related to `item` and the users who like it.
    pub async fn item_insight(&self, item: &str, timeout: Duration) -> Result<ItemInsight> {
        let client = self.client()?;
        client.request_item_recommendations(item)?;
        client.request_item_similar_users(item)?;
        let recommendations = wait_for(timeout, || {
            Some(client.item_recommendations(item)).filter(|found| !found.is_empty())
        })
        .await
        .unwrap_or_default();
        let users = wait_for(Duration::from_millis(500), || {
            Some(client.item_similar_users(item)).filter(|found| !found.is_empty())
        })
        .await
        .unwrap_or_default();
        Ok(ItemInsight {
            recommendations,
            users,
        })
    }
}

/// What the server knows about one item: related items and the users who like it.
#[derive(Debug, Clone, Default)]
pub struct ItemInsight {
    pub recommendations: Vec<Recommendation>,
    pub users: Vec<String>,
}

type Pair = (Vec<Recommendation>, Vec<Recommendation>);

fn collect(client: &Client, mine: Option<Pair>, global: Option<Pair>) -> Recommendations {
    let (recommended, unrecommended) = mine.unwrap_or_default();
    Recommendations {
        recommended,
        unrecommended,
        global: global.map(|(liked, _)| liked).unwrap_or_default(),
        similar_users: client.similar_users(),
    }
}
