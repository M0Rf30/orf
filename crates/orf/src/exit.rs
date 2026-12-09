// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt;
use std::process::ExitCode;

use orf_core::Error;

/// The process exit codes. Scripts may rely on them; the first eight follow soulseek-rs's CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Exit {
    /// Done.
    Ok = 0,
    /// Anything not listed below.
    Failure = 1,
    /// Wrong arguments or settings. (clap exits with 2 for a malformed command line.)
    Usage = 2,
    /// The server could not be reached.
    Connection = 3,
    /// The search found nothing, or the peer does not share the file.
    NoResults = 4,
    /// Gave up waiting.
    Timeout = 5,
    /// The transfer failed or was cancelled.
    Transfer = 6,
    /// The server session ended mid-command.
    SessionLost = 7,
    /// The server refused the username or password.
    LoginRejected = 8,
    /// Interrupted with Ctrl-C (128 + SIGINT).
    Interrupted = 130,
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        Self::from(exit as u8)
    }
}

/// A command that did not succeed: what to tell the user, and how to exit.
#[derive(Debug)]
pub struct Failure {
    pub exit: Exit,
    pub message: String,
}

impl Failure {
    pub fn new(exit: Exit, message: impl Into<String>) -> Self {
        Self {
            exit,
            message: message.into(),
        }
    }

    pub fn no_results(message: impl Into<String>) -> Self {
        Self::new(Exit::NoResults, message)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let exit = match &error {
            Error::Config(_) | Error::Import(_) => Exit::Usage,
            Error::Connection(_) | Error::NotConnected => Exit::Connection,
            Error::LoginRejected(_) => Exit::LoginRejected,
            Error::SessionLost(_) => Exit::SessionLost,
            Error::Timeout(_) => Exit::Timeout,
            Error::NotShared { .. } => Exit::NoResults,
            Error::Transfer(_) | Error::Cancelled | Error::Filtered { .. } => Exit::Transfer,
            Error::Protocol(_) | Error::Store(_) | Error::Share(_) | Error::Io { .. } => {
                Exit::Failure
            }
        };
        Self::new(exit, error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_are_stable() {
        let codes: Vec<u8> = [
            Exit::Ok,
            Exit::Failure,
            Exit::Usage,
            Exit::Connection,
            Exit::NoResults,
            Exit::Timeout,
            Exit::Transfer,
            Exit::SessionLost,
            Exit::LoginRejected,
            Exit::Interrupted,
        ]
        .iter()
        .map(|exit| *exit as u8)
        .collect();
        assert_eq!(codes, [0, 1, 2, 3, 4, 5, 6, 7, 8, 130]);
    }

    #[test]
    fn engine_errors_map_to_distinct_exit_codes() {
        let exit = |error: Error| Failure::from(error).exit;
        assert_eq!(exit(Error::LoginRejected("x".into())), Exit::LoginRejected);
        assert_eq!(exit(Error::Connection("x".into())), Exit::Connection);
        assert_eq!(exit(Error::SessionLost("x".into())), Exit::SessionLost);
        assert_eq!(exit(Error::Timeout("x".into())), Exit::Timeout);
        assert_eq!(
            exit(Error::NotShared {
                user: "u".into(),
                path: "p".into()
            }),
            Exit::NoResults
        );
        assert_eq!(exit(Error::Transfer("x".into())), Exit::Transfer);
    }
}
