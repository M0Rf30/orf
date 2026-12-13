// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The leech detector's decisions, after Nicotine+'s `leech_detector` plugin.
//!
//! [`Detector`] holds what was probed this session and turns each news item into [`Effect`]s
//! for the task to carry out; it touches neither the engine nor the store.

use std::collections::HashMap;

use orf_core::settings::LeechDetectorSettings;

/// Where a user is in the probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// Waiting for the server's statistics.
    RequestingStats,
    /// The server says nothing is shared; the shares are being browsed to verify.
    RequestingShares,
    /// Shares enough, or is a buddy.
    Okay,
    /// A leecher, to be messaged once their upload is done.
    Pending,
    /// Dealt with this session.
    Processed,
}

/// Where the numbers come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The server's statistics, which SoulseekQt reports once at startup.
    Server,
    /// The user's own share listing.
    Peer,
}

/// What the task has to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Ask the server for the user's statistics.
    RequestStats(String),
    /// Browse the user's shares and report the counts with [`Detector::on_shares`].
    BrowseShares(String),
    /// Take the user off the list of messaged leechers.
    Forget(String),
    /// Put the user on the list of messaged leechers.
    Remember(String),
    /// Send a private message.
    Message { user: String, text: String },
    /// Say what was decided.
    Log(String),
}

/// What was probed this session.
#[derive(Debug)]
pub struct Detector {
    settings: LeechDetectorSettings,
    probed: HashMap<String, Probe>,
}

impl Detector {
    #[must_use]
    pub fn new(settings: LeechDetectorSettings) -> Self {
        Self {
            settings,
            probed: HashMap::new(),
        }
    }

    /// An upload was queued by `user`: a user not seen this session is probed.
    pub fn on_upload_queued(&mut self, user: &str) -> Vec<Effect> {
        if self.probed.contains_key(user) {
            return Vec::new();
        }
        self.probed.insert(user.to_owned(), Probe::RequestingStats);
        vec![Effect::RequestStats(user.to_owned())]
    }

    /// The server reported `user`'s statistics.
    pub fn on_stats(
        &mut self,
        user: &str,
        files: u32,
        folders: u32,
        buddy: bool,
        messaged: bool,
    ) -> Vec<Effect> {
        self.check(user, files, folders, Source::Server, buddy, messaged)
    }

    /// The browse of `user`'s shares counted `files` in `folders`.
    pub fn on_shares(
        &mut self,
        user: &str,
        files: u32,
        folders: u32,
        buddy: bool,
        messaged: bool,
    ) -> Vec<Effect> {
        self.check(user, files, folders, Source::Peer, buddy, messaged)
    }

    /// The browse of `user`'s shares failed: they are left alone rather than judged on a number
    /// the server may have out of date.
    pub fn on_shares_failed(&mut self, user: &str, reason: &str) -> Vec<Effect> {
        if self.probed.get(user) != Some(&Probe::RequestingShares) {
            return Vec::new();
        }
        self.probed.insert(user.to_owned(), Probe::Processed);
        vec![Effect::Log(format!(
            "Could not verify the shares of {user} ({reason}), not judging them"
        ))]
    }

    fn check(
        &mut self,
        user: &str,
        files: u32,
        folders: u32,
        source: Source,
        buddy: bool,
        messaged: bool,
    ) -> Vec<Effect> {
        let Some(&state) = self.probed.get(user) else {
            // Not a user being watched.
            return Vec::new();
        };
        if state == Probe::Okay {
            return Vec::new();
        }
        if state == Probe::RequestingShares && source != Source::Peer {
            // The browse is under way; the server's numbers are what it is checking.
            return Vec::new();
        }
        let accepted = files >= self.settings.min_files && folders >= self.settings.min_folders;
        if accepted || buddy {
            self.probed.insert(user.to_owned(), Probe::Okay);
            let mut effects = Vec::new();
            if messaged {
                effects.push(Effect::Forget(user.to_owned()));
            }
            effects.push(Effect::Log(if accepted {
                format!("User {user} is okay, sharing {files} files in {folders} folders.")
            } else {
                format!(
                    "Buddy {user} is sharing {files} files in {folders} folders. Not complaining."
                )
            }));
            return effects;
        }
        if !matches!(state, Probe::RequestingStats | Probe::RequestingShares) {
            // Dealt with this session.
            return Vec::new();
        }
        if messaged {
            self.probed.insert(user.to_owned(), Probe::Processed);
            return Vec::new();
        }
        if (files == 0 || folders == 0) && state != Probe::RequestingShares {
            // SoulseekQt reports its numbers to the server once, at startup: look for real.
            self.probed.insert(user.to_owned(), Probe::RequestingShares);
            return vec![
                Effect::Log(format!(
                    "User {user} has no shared files according to the server, requesting shares to verify…"
                )),
                Effect::BrowseShares(user.to_owned()),
            ];
        }
        self.probed.insert(user.to_owned(), Probe::Pending);
        let then = if self.settings.message.trim().is_empty() {
            "log"
        } else {
            "message"
        };
        vec![Effect::Log(format!(
            "Leecher detected, {user} is only sharing {files} files in {folders} folders. Going to {then} leecher after transfer…"
        ))]
    }

    /// An upload to `user` finished.
    pub fn on_upload_finished(&mut self, user: &str) -> Vec<Effect> {
        if self.probed.get(user) != Some(&Probe::Pending) {
            return Vec::new();
        }
        self.probed.insert(user.to_owned(), Probe::Processed);
        let lines = message_lines(&self.settings);
        if lines.is_empty() {
            return vec![Effect::Log(format!(
                "Leecher {user} doesn't share enough files. No message is specified in the settings."
            ))];
        }
        let mut effects: Vec<Effect> = lines
            .into_iter()
            .map(|text| Effect::Message {
                user: user.to_owned(),
                text,
            })
            .collect();
        effects.push(Effect::Remember(user.to_owned()));
        effects.push(Effect::Log(format!(
            "Leecher {user} doesn't share enough files. Message sent."
        )));
        effects
    }
}

/// The message to send, one entry per non-empty line, with `%files%` and `%folders%` replaced
/// by the minimums.
#[must_use]
pub fn message_lines(settings: &LeechDetectorSettings) -> Vec<String> {
    settings
        .message
        .lines()
        .map(|line| {
            line.replace("%files%", &settings.min_files.to_string())
                .replace("%folders%", &settings.min_folders.to_string())
        })
        .filter(|line| !line.trim().is_empty())
        .collect()
}

/// The number of files and folders in a share listing's paths (`\`-separated).
#[must_use]
pub fn count_shares<'a>(paths: impl IntoIterator<Item = &'a str>) -> (u32, u32) {
    let mut files = 0_u32;
    let mut folders = std::collections::HashSet::new();
    for path in paths {
        files = files.saturating_add(1);
        if let Some((folder, _)) = path.rsplit_once(['\\', '/']) {
            folders.insert(folder);
        }
    }
    (files, u32::try_from(folders.len()).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> LeechDetectorSettings {
        LeechDetectorSettings {
            enabled: true,
            min_files: 10,
            min_folders: 2,
            message: "Share more than %files% files\n\nin %folders% folders, please".into(),
        }
    }

    fn queued(detector: &mut Detector, user: &str) {
        assert_eq!(
            detector.on_upload_queued(user),
            [Effect::RequestStats(user.to_owned())]
        );
    }

    fn logs(effects: &[Effect]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Log(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_user_is_probed_once_per_session() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "bob");
        assert!(detector.on_upload_queued("bob").is_empty());
    }

    #[test]
    fn stats_of_unprobed_users_are_ignored() {
        let mut detector = Detector::new(settings());
        assert!(detector.on_stats("bob", 0, 0, false, false).is_empty());
    }

    #[test]
    fn a_user_sharing_enough_is_okay_and_forgiven() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "bob");
        let effects = detector.on_stats("bob", 10, 2, false, true);
        assert_eq!(effects[0], Effect::Forget("bob".into()));
        assert!(logs(&effects)[0].contains("is okay"));
        // Later numbers change nothing.
        assert!(detector.on_stats("bob", 0, 0, false, false).is_empty());
        assert!(detector.on_upload_finished("bob").is_empty());
    }

    #[test]
    fn buddies_are_never_complained_about() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "pal");
        let effects = detector.on_stats("pal", 3, 1, true, false);
        assert!(logs(&effects)[0].contains("Buddy pal"));
        assert!(detector.on_upload_finished("pal").is_empty());
    }

    #[test]
    fn too_few_folders_alone_is_a_leecher() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "bob");
        let effects = detector.on_stats("bob", 500, 1, false, false);
        assert!(logs(&effects)[0].contains("Going to message"));
    }

    #[test]
    fn a_leecher_is_messaged_when_the_upload_finishes() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "bob");
        detector.on_stats("bob", 3, 1, false, false);
        let effects = detector.on_upload_finished("bob");
        let texts: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Message { user, text } => Some((user.as_str(), text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            [
                ("bob", "Share more than 10 files"),
                ("bob", "in 2 folders, please")
            ]
        );
        assert!(effects.contains(&Effect::Remember("bob".into())));
        // Only once.
        assert!(detector.on_upload_finished("bob").is_empty());
    }

    #[test]
    fn nothing_is_sent_before_the_upload_finishes() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "bob");
        detector.on_stats("bob", 3, 1, false, false);
        assert!(detector.on_upload_queued("bob").is_empty());
        assert!(detector.on_stats("bob", 3, 1, false, false).is_empty());
    }

    #[test]
    fn an_already_messaged_leecher_is_not_messaged_again() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "bob");
        assert!(detector.on_stats("bob", 3, 1, false, true).is_empty());
        assert!(detector.on_upload_finished("bob").is_empty());
    }

    #[test]
    fn an_empty_message_only_logs() {
        let mut detector = Detector::new(LeechDetectorSettings {
            message: " \n".into(),
            ..settings()
        });
        queued(&mut detector, "bob");
        let effects = detector.on_stats("bob", 3, 1, false, false);
        assert!(logs(&effects)[0].contains("Going to log"));
        let effects = detector.on_upload_finished("bob");
        assert!(matches!(effects.as_slice(), [Effect::Log(_)]));
    }

    #[test]
    fn zero_files_from_the_server_is_verified_by_browsing() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "bob");
        let effects = detector.on_stats("bob", 0, 0, false, false);
        assert!(effects.contains(&Effect::BrowseShares("bob".into())));
        // Further server numbers wait for the browse.
        assert!(detector.on_stats("bob", 0, 0, false, false).is_empty());
        // The browse finds a real library: okay.
        let effects = detector.on_shares("bob", 400, 30, false, false);
        assert!(logs(&effects)[0].contains("is okay"));
    }

    #[test]
    fn a_browse_confirming_nothing_makes_a_leecher() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "bob");
        detector.on_stats("bob", 0, 5, false, false);
        let effects = detector.on_shares("bob", 0, 0, false, false);
        assert!(logs(&effects)[0].contains("Leecher detected"));
        assert!(!detector.on_upload_finished("bob").is_empty());
    }

    #[test]
    fn a_failed_browse_leaves_the_user_alone() {
        let mut detector = Detector::new(settings());
        queued(&mut detector, "bob");
        detector.on_stats("bob", 0, 0, false, false);
        assert_eq!(detector.on_shares_failed("bob", "timeout").len(), 1);
        assert!(detector.on_upload_finished("bob").is_empty());
        assert!(detector.on_shares_failed("bob", "timeout").is_empty());
    }

    #[test]
    fn shares_are_counted_from_their_paths() {
        let paths = ["a\\x\\1.mp3", "a\\x\\2.mp3", "a\\y\\3.mp3", "4.mp3"];
        assert_eq!(count_shares(paths), (4, 2));
        assert_eq!(count_shares([]), (0, 0));
    }
}
