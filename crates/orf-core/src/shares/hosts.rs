// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of relay agents, kept in the share table beside the local ones.
//!
//! A controller shares what its agents share: their files are searched, browsed and listed like
//! any other. They are public (slskd has no permission levels, and the agent only ever sends
//! its public files), and their `real_path` is a place in the spool where a copy of the file
//! is made when a peer queues it (see [`RelayGate`](crate::relay::RelayGate)).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use soulseek_rs::ResolvedFile;

use super::{PermissionLevel, ShareTable, Shares, TableFile, read, write};
use crate::relay::RemoteFile;

/// Whose files in the table are an agent's.
#[derive(Debug)]
pub(super) struct Remote {
    spool: PathBuf,
    /// Virtual path → the host that shares it.
    owner: HashMap<String, Arc<str>>,
}

impl Default for Remote {
    fn default() -> Self {
        Self {
            spool: std::env::temp_dir().join("orf-relay"),
            owner: HashMap::new(),
        }
    }
}

impl Remote {
    fn spool_path(&self, host: &str, virtual_path: &str) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        host.hash(&mut hasher);
        virtual_path.hash(&mut hasher);
        self.spool.join(format!("{:016x}", hasher.finish()))
    }

    /// Puts the agents' files of `old` into `new`, a table rebuilt from the store, unless a local
    /// file has the path now.
    pub(super) fn carry_over(&mut self, old: &ShareTable, new: &mut ShareTable) {
        for file in old.iter() {
            if !self.owner.contains_key(&file.virtual_path) {
                continue;
            }
            if new
                .get(&file.virtual_path)
                .is_some_and(|local| local.virtual_path == file.virtual_path)
            {
                self.owner.remove(&file.virtual_path);
            } else {
                new.insert(file.clone());
            }
        }
    }
}

/// What [`Shares::replace_host`] did with a host's list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostUpdate {
    /// Files now shared.
    pub shared: usize,
    /// Files left out: a folder name a local share or another agent already has, or a path that
    /// is not one.
    pub skipped: usize,
}

/// A file that is an agent's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLocation {
    pub host: Arc<str>,
    /// The path as the table has it, whatever case the peer asked in.
    pub virtual_path: String,
    /// Where its copy goes.
    pub spool_path: PathBuf,
}

/// The folder a virtual path is in, as the top of the tree: `Alias` of `Alias\a\b.mp3`.
fn alias(virtual_path: &str) -> Option<&str> {
    virtual_path
        .split_once('\\')
        .map(|(alias, _)| alias)
        .filter(|alias| !alias.is_empty())
}

impl Shares {
    /// Where agents' files are copied to when a peer asks for one.
    pub fn set_spool_dir(&self, dir: PathBuf) {
        let mut remote = write(&self.remote);
        remote.spool = dir;
        // The copies live at fixed places under it: the table's paths follow the directory.
        let mut table = write(&self.table);
        let moved: Vec<TableFile> = table
            .iter()
            .filter_map(|file| {
                let host = remote.owner.get(&file.virtual_path)?;
                Some(TableFile {
                    real_path: remote.spool_path(host, &file.virtual_path),
                    ..file.clone()
                })
            })
            .collect();
        for file in moved {
            table.insert(file);
        }
    }

    /// Where agents' files are copied to.
    #[must_use]
    pub fn spool_dir(&self) -> PathBuf {
        read(&self.remote).spool.clone()
    }

    /// Makes the files of `host` the given ones. A path whose first folder is a local root, or
    /// that another agent shares already, is left out, so one name never leads to two places.
    pub fn replace_host(&self, host: &str, files: &[RemoteFile]) -> HostUpdate {
        let host: Arc<str> = host.into();
        let local_roots: Vec<String> = read(&self.roots)
            .iter()
            .map(|root| root.name.clone())
            .collect();
        let mut remote = write(&self.remote);
        let mut table = write(&self.table);
        let old: Vec<String> = remote
            .owner
            .iter()
            .filter(|(_, owner)| **owner == host)
            .map(|(path, _)| path.clone())
            .collect();
        table.remove_paths(old.iter().map(String::as_str));
        for path in &old {
            remote.owner.remove(path);
        }
        let mut update = HostUpdate::default();
        for file in files {
            let usable = alias(&file.virtual_path).is_some_and(|alias| {
                !local_roots.iter().any(|root| root == alias)
                    && !file.virtual_path.chars().any(char::is_control)
            }) && table
                .get(&file.virtual_path)
                .is_none_or(|existing| existing.virtual_path != file.virtual_path);
            if !usable {
                update.skipped += 1;
                continue;
            }
            table.insert(TableFile {
                virtual_path: file.virtual_path.clone(),
                real_path: remote.spool_path(&host, &file.virtual_path),
                size: file.size,
                attributes: file.attributes,
                level: PermissionLevel::Public,
            });
            remote.owner.insert(file.virtual_path.clone(), host.clone());
            update.shared += 1;
        }
        drop(table);
        drop(remote);
        self.touch();
        update
    }

    /// Stops sharing the files of `host`.
    pub fn remove_host(&self, host: &str) {
        self.replace_host(host, &[]);
    }

    /// The hosts whose files are shared, with how many.
    #[must_use]
    pub fn hosts(&self) -> Vec<(String, usize)> {
        let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
        for host in read(&self.remote).owner.values() {
            *counts.entry(host.to_string()).or_default() += 1;
        }
        counts.into_iter().collect()
    }

    /// Whom the file under `virtual_path` belongs to, when it is an agent's.
    #[must_use]
    pub fn remote_location(&self, virtual_path: &str) -> Option<RemoteLocation> {
        let canonical = read(&self.table)
            .get(virtual_path)
            .map(|file| file.virtual_path.clone())?;
        let remote = read(&self.remote);
        let host = remote.owner.get(&canonical)?.clone();
        let spool_path = remote.spool_path(&host, &canonical);
        Some(RemoteLocation {
            host,
            virtual_path: canonical,
            spool_path,
        })
    }

    /// The public files of this machine, for an agent to tell its controller about.
    #[must_use]
    pub fn export_public(&self) -> Vec<RemoteFile> {
        let remote = read(&self.remote);
        read(&self.table)
            .iter()
            .filter(|file| {
                file.level == PermissionLevel::Public
                    && !remote.owner.contains_key(&file.virtual_path)
            })
            .map(|file| RemoteFile {
                virtual_path: file.virtual_path.clone(),
                size: file.size,
                attributes: file.attributes,
            })
            .collect()
    }

    /// The local public file under `virtual_path`: what an agent serves its controller.
    #[must_use]
    pub fn resolve_public(&self, virtual_path: &str) -> Option<ResolvedFile> {
        let file = read(&self.table).get(virtual_path)?.clone();
        let remote = read(&self.remote);
        (file.level == PermissionLevel::Public && !remote.owner.contains_key(&file.virtual_path))
            .then_some(ResolvedFile {
                real_path: file.real_path,
                size: file.size,
            })
    }

    /// A number that changes whenever the files change.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(super) fn touch(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}
