// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `orf share`: which folders are shared, and with whom.

use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};
use orf_core::shares::{PermissionLevel, ShareRootConfig};
use orf_core::{Config, Engine, import};

use crate::commands::emit;
use crate::exit::{Exit, Failure};

/// Who may see a shared folder.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Level {
    /// Everyone.
    Public,
    /// Buddies only.
    Buddy,
    /// Trusted buddies only.
    Trusted,
}

impl From<Level> for PermissionLevel {
    fn from(level: Level) -> Self {
        match level {
            Level::Public => Self::Public,
            Level::Buddy => Self::Buddy,
            Level::Trusted => Self::Trusted,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Share {
    /// Share a folder. Writes orf.toml (the previous file is kept as orf.toml.bak); a running
    /// `orf serve` or `orfd` reads the shared folders at start, so restart it for the change to
    /// take effect.
    Add {
        folder: PathBuf,
        /// The name peers see for the folder [default: the folder's own name].
        #[arg(long)]
        name: Option<String>,
        /// Who may see it.
        #[arg(long, value_enum, default_value_t = Level::Public)]
        level: Level,
    },
    /// Stop sharing a folder, given by its path or by the name peers see.
    Remove { folder: String },
    /// List the shared folders: level, name and path (tab separated).
    List,
    /// Scan the shared folders for changes, and print what changed.
    Rescan,
}

/// `add`, `remove` and `list` only touch the settings file.
pub fn edit(settings: Option<PathBuf>, command: Share) -> Result<(), Failure> {
    let path = settings
        .or_else(Config::path)
        .ok_or_else(|| Failure::new(Exit::Usage, "no settings file location; pass --config"))?;
    let mut config = import::load_base(&path).map_err(into_failure)?;
    match command {
        Share::Add {
            folder,
            name,
            level,
        } => {
            let folder = std::fs::canonicalize(&folder).map_err(|error| {
                Failure::new(
                    Exit::Usage,
                    format!("cannot use {}: {error}", folder.display()),
                )
            })?;
            if !folder.is_dir() {
                return Err(Failure::new(
                    Exit::Usage,
                    format!("{} is not a folder", folder.display()),
                ));
            }
            let roots = &mut config.shares.roots;
            if roots.iter().any(|root| root.path == folder) {
                return Err(Failure::new(
                    Exit::Usage,
                    format!("{} is shared already", folder.display()),
                ));
            }
            roots.push(ShareRootConfig {
                path: folder.clone(),
                name,
                level: level.into(),
            });
            import::write_config(&path, &config).map_err(into_failure)?;
            emit(&format!("sharing {}", folder.display()));
        }
        Share::Remove { folder } => {
            let canonical = std::fs::canonicalize(&folder).ok();
            let roots = &mut config.shares.roots;
            let before = roots.len();
            roots.retain(|root| {
                let by_path = root.path.as_os_str() == folder.as_str()
                    || canonical.as_ref().is_some_and(|path| *path == root.path);
                let by_name = root_name(root) == folder;
                !(by_path || by_name)
            });
            if roots.len() == before {
                return Err(Failure::new(
                    Exit::Usage,
                    format!("{folder} is not a shared folder"),
                ));
            }
            import::write_config(&path, &config).map_err(into_failure)?;
            emit(&format!("stopped sharing {folder}"));
        }
        Share::List => {
            for root in &config.shares.roots {
                emit(&format!(
                    "{}\t{}\t{}",
                    level_name(root.level),
                    root_name(root),
                    root.path.display()
                ));
            }
        }
        // Needs the engine; see `rescan`.
        Share::Rescan => {}
    }
    Ok(())
}

/// `orf share rescan`: scans without logging in.
pub async fn rescan(engine: &Engine) -> Result<(), Failure> {
    let report = engine.rescan_shares().await?;
    let shares = engine.shares().await?;
    emit(&format!(
        "{} added, {} updated, {} removed, {} unchanged, {} skipped; sharing {} files in {} folders",
        report.added,
        report.updated,
        report.removed,
        report.unchanged,
        report.skipped,
        shares.file_count(),
        shares.folder_count(),
    ));
    if report.unreadable_roots > 0 {
        return Err(Failure::new(
            Exit::Failure,
            format!(
                "{} shared folders could not be read",
                report.unreadable_roots
            ),
        ));
    }
    Ok(())
}

fn root_name(root: &ShareRootConfig) -> String {
    root.name.clone().unwrap_or_else(|| {
        root.path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    })
}

const fn level_name(level: PermissionLevel) -> &'static str {
    match level {
        PermissionLevel::Public => "public",
        PermissionLevel::Buddy => "buddy",
        PermissionLevel::Trusted => "trusted",
    }
}

fn into_failure(error: import::ImportError) -> Failure {
    Failure::from(orf_core::Error::from(error))
}
