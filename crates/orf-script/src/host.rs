// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

/// What scripts can do to the process that runs them: the engine side of the script actions.
///
/// Called on a script's own thread, so an implementation must not block: it starts the work
/// (on its async runtime, or through its command queue) and returns. An `Err` becomes an
/// exception the script's handler sees.
pub trait Host: Send + Sync + 'static {
    /// The Soulseek account that is logged in, if it is known.
    fn username(&self) -> Option<String>;

    /// Sends a private message.
    fn send_private_message(&self, user: &str, text: &str) -> Result<(), String>;

    /// Says something in a room we are in.
    fn say_in_room(&self, room: &str, text: &str) -> Result<(), String>;

    /// Starts a search; its responses come back as `search_response` events.
    fn search(&self, query: &str) -> Result<(), String>;

    /// Queues the download of one file, as the user's own download of it would be; `size` is
    /// zero when the script does not know it.
    fn download(&self, user: &str, path: &str, size: u64) -> Result<(), String>;
}
