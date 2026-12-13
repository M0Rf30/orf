// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What scripts can do of the daemon: send messages, search, and download. Like automation's
//! host it holds the daemon weakly, since the daemon owns the scripts.

use std::sync::{Arc, Weak};
use std::time::Duration;

use orf_script::Host;
use tokio::runtime::Handle;

use crate::daemon::Daemon;
use crate::searches::SearchParams;
use crate::transfers::FileRequest;

/// How long a script's search collects responses.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);

/// The daemon as the [`Host`] of the scripts.
pub struct DaemonScriptHost {
    daemon: Weak<Daemon>,
    runtime: Handle,
}

impl DaemonScriptHost {
    /// Must be created inside the daemon's runtime: the actions that wait on the store are
    /// spawned onto it.
    #[must_use]
    pub fn new(daemon: Weak<Daemon>) -> Self {
        Self {
            daemon,
            runtime: Handle::current(),
        }
    }

    fn daemon(&self) -> Result<Arc<Daemon>, String> {
        self.daemon
            .upgrade()
            .ok_or_else(|| "the daemon is shutting down".to_owned())
    }

    fn online(daemon: &Daemon) -> Result<(), String> {
        if daemon.engine.is_connected() {
            Ok(())
        } else {
            Err("not connected to Soulseek".to_owned())
        }
    }
}

impl Host for DaemonScriptHost {
    fn username(&self) -> Option<String> {
        Some(self.daemon.upgrade()?.own_name()).filter(|name| !name.is_empty())
    }

    fn send_private_message(&self, user: &str, text: &str) -> Result<(), String> {
        let daemon = self.daemon()?;
        Self::online(&daemon)?;
        if text.trim().is_empty() {
            return Err("the message must not be blank".to_owned());
        }
        let (user, text) = (user.to_owned(), text.to_owned());
        self.runtime.spawn(async move {
            if let Err(error) = daemon.send_private(&user, &text).await {
                tracing::warn!(%user, "a script's message was not sent: {}", error.message);
            }
        });
        Ok(())
    }

    fn say_in_room(&self, room: &str, text: &str) -> Result<(), String> {
        let daemon = self.daemon()?;
        Self::online(&daemon)?;
        if daemon.chat.view(room).is_none() {
            return Err(format!("not in the room {room}"));
        }
        daemon
            .engine
            .say_in_room(room, text)
            .map_err(|error| error.to_string())
    }

    fn search(&self, query: &str) -> Result<(), String> {
        let daemon = self.daemon()?;
        Self::online(&daemon)?;
        let limits = &daemon.config().search;
        let params = SearchParams {
            id: None,
            query: query.to_owned(),
            timeout: SEARCH_TIMEOUT,
            response_limit: limits.response_limit,
            file_limit: limits.file_limit,
            filter_responses: true,
            min_file_count: 1,
            max_queue_length: u32::MAX,
            min_upload_speed: 0,
        };
        daemon
            .start_search(params)
            .map(|_| ())
            .map_err(|error| error.message)
    }

    fn download(&self, user: &str, path: &str, size: u64) -> Result<(), String> {
        let daemon = self.daemon()?;
        Self::online(&daemon)?;
        if path.trim().is_empty() {
            return Err("the file name must not be blank".to_owned());
        }
        let (user, file) = (
            user.to_owned(),
            FileRequest {
                path: path.to_owned(),
                size: (size > 0).then_some(size),
            },
        );
        self.runtime.spawn(async move {
            match daemon.enqueue_downloads(&user, vec![file], None).await {
                Ok(done) => {
                    for (path, why) in done.failed {
                        tracing::warn!(%user, %path, "a script's download was not queued: {why}");
                    }
                }
                Err(error) => {
                    tracing::warn!(%user, "a script's download was not queued: {}", error.message);
                }
            }
        });
        Ok(())
    }
}
