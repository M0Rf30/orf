// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Development seeding: with `ORF_UI_QUERY` or `ORF_UI_SEED=1` set, the window fills itself with
//! real traffic once it is signed in, so a screenshot or a bug report shows populated screens.
//! Nothing here runs unless one of those variables is set, and it only issues the commands a
//! user could (a search, downloads, a browse, a room join).

use std::collections::HashSet;

use orf_api::SearchResponse;

use crate::model::Command;

/// The room the seeded session joins.
const ROOM: &str = "indie-lounge";
const LIKES: &[&str] = &[
    "post-rock",
    "slowcore",
    "tortoise",
    "this mortal coil",
    "king gizzard",
    "enya",
    "joan baez",
    "dream pop",
    "field recordings",
    "4ad",
];
const DISLIKES: &[&str] = &["nu metal", "autotune", "eurodance"];
const WISHES: &[&str] = &[
    "joan baez diamonds rust",
    "stone temple pilots acoustic mpc",
    "tnt tortoise remaster 2012",
    "this mortal coil blood",
    "butterfly 3000 vinyl 24 96",
    "enya paint the sky with stars",
];
const BUDDIES: &[&str] = &["velvet_ferry", "stygian_tape", "zagreus_fm"];
/// How many peers are downloaded from, and how many files from each.
const PEERS: usize = 3;
const FILES: usize = 4;

#[derive(Default)]
pub struct Seed {
    query: Option<String>,
    on: bool,
    peers: HashSet<String>,
    started: bool,
    /// `ORF_UI_POSE`: `select` or `menu` pose the Downloads list for a screenshot.
    pose: Option<String>,
}

impl Seed {
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            query: std::env::var("ORF_UI_QUERY").ok().filter(|q| !q.is_empty()),
            on: std::env::var("ORF_UI_SEED").is_ok_and(|v| v == "1"),
            pose: std::env::var("ORF_UI_POSE").ok().filter(|p| !p.is_empty()),
            ..Self::default()
        }
    }

    /// The pose to strike, once, when the Downloads list has enough rows to show it.
    pub fn take_pose(&mut self, rows: usize) -> Option<String> {
        if rows < 6 {
            return None;
        }
        self.pose.take()
    }

    /// The search to run when the session first comes online.
    pub fn first_query(&mut self) -> Option<String> {
        if std::mem::replace(&mut self.started, true) {
            return None;
        }
        self.query.clone()
    }

    /// Commands for the first time the session is online.
    pub fn on_online(&self) -> Vec<Command> {
        if !self.on {
            return Vec::new();
        }
        let mut commands = vec![Command::JoinRoom { room: ROOM.into() }];
        for item in LIKES {
            commands.push(Command::AddInterest {
                item: (*item).into(),
                like: true,
            });
        }
        for item in DISLIKES {
            commands.push(Command::AddInterest {
                item: (*item).into(),
                like: false,
            });
        }
        for query in WISHES {
            commands.push(Command::AddWish {
                query: (*query).into(),
            });
        }
        for user in BUDDIES {
            commands.push(Command::AddBuddy {
                user: (*user).into(),
            });
        }
        commands.push(Command::RefreshRecommendations);
        commands
    }

    /// Downloads to start for an answer to the seeded search, and the peer to open in Browse and
    /// User Info when it is the first.
    pub fn on_response(&mut self, response: &SearchResponse) -> (Vec<Command>, bool) {
        if !self.on || self.peers.len() >= PEERS || !self.peers.insert(response.user.clone()) {
            return (Vec::new(), false);
        }
        let commands = response
            .files
            .iter()
            .take(FILES)
            .map(|file| Command::Download {
                user: response.user.clone(),
                path: file.path.clone(),
                size: file.size,
            })
            .collect();
        (commands, self.peers.len() == 1)
    }
}
