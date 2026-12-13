// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! orf's script runtime: user scripts that react to what happens on Soulseek.
//!
//! A script is a `*.rhai` file in the scripts folder (see
//! [`ScriptSettings`](orf_core::settings::ScriptSettings)). The ones listed in `[scripts]
//! enabled` run in Rhai, each in an engine and on a thread of its own,
//! so a slow or broken script cannot hold up another one or the engine:
//!
//! - **Events.** A script subscribes with `on("private_message", |event| …)`; the names are
//!   in [`EventKind`], and [`Event::from_engine`] turns the engine's events into them. The
//!   process that runs the engine can add its own with [`Scripts::dispatch`].
//! - **Actions.** `send_private_message`, `say_in_room`, `search`, `download`, `log` and the
//!   timers (`set_timeout`, `set_interval`) reach the process through its [`Host`].
//! - **Sandbox.** A script sees the Rhai language, its standard functions and the actions above, and
//!   nothing else: no files, no network, no processes, no modules. A load or handler that
//!   runs past `timeout_ms` is interrupted, a script is held to `memory_limit_mb` of memory,
//!   and its actions are limited to `actions_per_minute`.
//!
//! The daemon and the desktop app's local engine both start a [`Scripts`] and implement
//! [`Host`]; changes to the enabled list are theirs to write to `orf.toml`.

mod error;
mod event;
mod host;
mod scripts;
mod worker;

pub use error::{Error, Result};
pub use event::{Event, EventKind};
pub use host::Host;
pub use scripts::Scripts;
