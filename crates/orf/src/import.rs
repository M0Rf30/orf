// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `orf import`: one-time migration from Nicotine+ and slskd.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use orf_core::import::{self, ImportCounts, ImportError, Imported, nicotine, slskd};
use orf_core::store::now;
use orf_core::{Config, Store};

use crate::exit::{Exit, Failure};

#[derive(Debug, Subcommand)]
pub enum Source {
    /// Import from Nicotine+: its config file and the downloads.json and uploads.json lists.
    Nicotine {
        /// Nicotine+'s settings file [default: nicotine/config in the XDG config directory].
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,
        /// The directory with downloads.json and uploads.json [default: nicotine in the XDG
        /// data directory].
        #[arg(long, value_name = "DIR")]
        data: Option<PathBuf>,
        #[command(flatten)]
        common: Common,
    },
    /// Import from slskd: slskd.yml, the SLSKD_* variables that override it, and its transfer
    /// history.
    Slskd {
        /// The slskd.yml to read; without it only the SLSKD_* variables are used.
        file: Option<PathBuf>,
        /// slskd's transfers.db [default: data/transfers.db in $SLSKD_APP_DIR or the slskd data
        /// directory; skipped when it is not there].
        #[arg(long, value_name = "FILE")]
        database: Option<PathBuf>,
        #[command(flatten)]
        common: Common,
    },
}

#[derive(Debug, Args)]
pub struct Common {
    /// Show the orf.toml that would be written and what would be imported, and change nothing.
    #[arg(long)]
    dry_run: bool,
}

pub fn run(settings: Option<PathBuf>, source: Source) -> Result<(), Failure> {
    let settings_path = settings
        .or_else(Config::path)
        .ok_or_else(|| Failure::new(Exit::Usage, "no settings file location; pass --config"))?;
    let base = import::load_base(&settings_path).map_err(into_failure)?;
    let at = now();
    let (imported, dry_run) = match source {
        Source::Nicotine {
            config,
            data,
            common,
        } => {
            let config = config
                .or_else(nicotine::default_config_path)
                .ok_or_else(|| {
                    Failure::new(Exit::Usage, "no Nicotine+ config location; pass --config")
                })?;
            let data = data.or_else(nicotine::default_data_dir).ok_or_else(|| {
                Failure::new(Exit::Usage, "no Nicotine+ data location; pass --data")
            })?;
            let imported =
                nicotine::import_files(&config, &data, base, at).map_err(into_failure)?;
            (imported, common.dry_run)
        }
        Source::Slskd {
            file,
            database,
            common,
        } => {
            let env = |name: &str| std::env::var(name).ok();
            let mut imported =
                slskd::import_files(file.as_deref(), &env, base).map_err(into_failure)?;
            // A history that is not at the default place is no loss; one that was asked for is.
            let explicit = database.is_some();
            let history = database.or_else(|| slskd::default_database_path(&env));
            match history.filter(|path| explicit || path.exists()) {
                Some(path) => {
                    imported
                        .transfers
                        .extend(slskd::read_transfers(&path).map_err(into_failure)?);
                }
                None => imported
                    .notes
                    .push("no slskd transfer history found; none imported".to_owned()),
            }
            (imported, common.dry_run)
        }
    };
    report(&imported, &settings_path, dry_run)
}

fn report(imported: &Imported, settings_path: &Path, dry_run: bool) -> Result<(), Failure> {
    for note in &imported.notes {
        eprintln!("orf: note: {note}");
    }
    if dry_run {
        // The same secrets the daemon's settings API hides.
        let mut shown = imported.config.clone();
        let hide = |secret: &mut String| {
            if !secret.is_empty() {
                *secret = "*****".to_owned();
            }
        };
        if shown.password.is_some() {
            shown.password = Some("*****".to_owned());
        }
        hide(&mut shown.automation.acoustid_key);
        hide(&mut shown.automation.discogs_token);
        hide(&mut shown.automation.lastfm_api_key);
        for target in &mut shown.automation.mpd {
            if target.password.is_some() {
                target.password = Some("*****".to_owned());
            }
        }
        for target in &mut shown.automation.opensubsonic {
            hide(&mut target.password);
        }
        let text = shown.to_toml().map_err(|e| into_failure(e.into()))?;
        println!("# {}\n{text}", settings_path.display());
        println!(
            "# would import {} buddies, {} list entries, {} wishlist entries, {} transfers",
            imported.users.len(),
            imported.list_entries.len(),
            imported.wishlist.len(),
            imported.transfers.len(),
        );
        return Ok(());
    }
    let database = std::env::var_os("ORF_DATABASE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| imported.config.database_path())
        .ok_or_else(|| {
            Failure::new(
                Exit::Usage,
                "no database location; set database in orf.toml",
            )
        })?;
    let store = Store::open(&database).map_err(|e| into_failure(e.into()))?;
    let counts = imported
        .apply(&store, now())
        .map_err(|e| into_failure(e.into()))?;
    // The rows are in; the settings follow, so a failure above leaves the old file alone.
    import::write_config(settings_path, &imported.config).map_err(into_failure)?;
    println!("wrote {}", settings_path.display());
    print_counts(&counts, &database);
    Ok(())
}

fn print_counts(counts: &ImportCounts, database: &Path) {
    println!(
        "added to {}: {} buddies, {} list entries, {} wishlist entries, {} transfers",
        database.display(),
        counts.users,
        counts.list_entries,
        counts.wishlist,
        counts.transfers,
    );
}

fn into_failure(error: ImportError) -> Failure {
    Failure::from(orf_core::Error::from(error))
}
