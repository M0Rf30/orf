// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The incremental scanner: walks a root, compares each file's size and mtime with what the
//! store knows, and reads audio attributes only for new and changed files.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use regex::RegexSet;

use super::ShareError;
use crate::store::{FileAttributes, ShareFileRow, ShareRootRow};

/// Reads the audio attributes (bitrate, duration, sample rate, bit depth) of a file.
pub trait AttributeProbe: Send + Sync {
    /// Attributes of `path`, or none when it is not audio or cannot be read.
    fn probe(&self, path: &Path) -> FileAttributes;
}

/// The probe orf uses: `tagcore::file`, which reads every format Symphonia does plus AC-3, TAK,
/// OptimFROG and TTA.
#[derive(Debug, Default, Clone, Copy)]
pub struct TagcoreProbe;

impl AttributeProbe for TagcoreProbe {
    fn probe(&self, path: &Path) -> FileAttributes {
        if !tagcore::file::is_supported(path) {
            return FileAttributes::default();
        }
        let Ok(loaded) = tagcore::file::load(path) else {
            return FileAttributes::default();
        };
        let properties = loaded.properties;
        FileAttributes {
            // tagcore reports bits per second; Soulseek wants kbit/s.
            bitrate: properties.bitrate.map(|bps| bps.saturating_add(500) / 1000),
            duration: properties.duration.map(|duration| {
                u32::try_from(duration.as_secs_f64().round() as u64).unwrap_or(u32::MAX)
            }),
            sample_rate: properties.sample_rate,
            bit_depth: properties.bits_per_sample.filter(|&bits| bits > 0),
            vbr: false,
        }
    }
}

/// What not to share.
#[derive(Debug, Clone)]
pub struct ScanFilters {
    patterns: RegexSet,
    hidden: bool,
    follow_symlinks: bool,
}

impl ScanFilters {
    /// `patterns` are regular expressions matched against a file or folder's full path;
    /// `hidden` shares names that start with a dot; `follow_symlinks` shares a symlinked file
    /// even when it points outside every share root (one that points inside a root is always shared).
    pub fn new(
        patterns: &[String],
        hidden: bool,
        follow_symlinks: bool,
    ) -> Result<Self, regex::Error> {
        Ok(Self {
            patterns: RegexSet::new(patterns)?,
            hidden,
            follow_symlinks,
        })
    }

    /// Whether the symlinked file at `path` is shared: its target must lie inside one of
    /// `roots` (canonical paths) unless symlinks are followed anywhere.
    fn allows_link(&self, path: &Path, roots: &[PathBuf]) -> bool {
        self.follow_symlinks
            || fs::canonicalize(path)
                .is_ok_and(|target| roots.iter().any(|root| target.starts_with(root)))
    }

    /// Whether the scan needs the canonical share roots (see [`Self::allows_link`]).
    pub(crate) const fn confines_links(&self) -> bool {
        !self.follow_symlinks
    }

    fn skips(&self, name: &str, path: &Path) -> bool {
        (!self.hidden && name.starts_with('.')) || self.patterns.is_match(&path.to_string_lossy())
    }
}

/// What a scan found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub added: usize,
    /// Files whose size or mtime changed.
    pub updated: usize,
    pub removed: usize,
    pub unchanged: usize,
    /// Entries left out for a filter, a non-UTF-8 name, a backslash in the name or a failed `stat`.
    pub skipped: usize,
    /// Roots that could not be read (their files are kept as they were).
    pub unreadable_roots: usize,
}

impl ScanReport {
    pub(crate) const fn merge(&mut self, other: &Self) {
        self.added += other.added;
        self.updated += other.updated;
        self.removed += other.removed;
        self.unchanged += other.unchanged;
        self.skipped += other.skipped;
        self.unreadable_roots += other.unreadable_roots;
    }
}

pub(crate) struct ScanOutcome {
    pub upserts: Vec<ShareFileRow>,
    pub removed: Vec<String>,
    pub report: ScanReport,
}

struct Found {
    rel_path: String,
    path: PathBuf,
    size: u64,
    mtime: i64,
}

pub(crate) fn scan_root(
    root: &ShareRootRow,
    known: &[ShareFileRow],
    filters: &ScanFilters,
    canonical_roots: &[PathBuf],
    probe: &dyn AttributeProbe,
) -> Result<ScanOutcome, ShareError> {
    let mut report = ScanReport::default();
    let (found, unread) = walk(Path::new(&root.path), filters, canonical_roots, &mut report)?;

    let known: HashMap<&str, &ShareFileRow> = known
        .iter()
        .map(|row| (row.rel_path.as_str(), row))
        .collect();
    let mut seen: std::collections::HashSet<&str> =
        std::collections::HashSet::with_capacity(found.len());
    let mut upserts = Vec::new();
    let mut to_probe: Vec<(usize, &Found)> = Vec::new();
    for file in &found {
        seen.insert(file.rel_path.as_str());
        match known.get(file.rel_path.as_str()) {
            Some(row) if row.size == file.size && row.mtime == file.mtime => report.unchanged += 1,
            existing => {
                if existing.is_some() {
                    report.updated += 1;
                } else {
                    report.added += 1;
                }
                to_probe.push((upserts.len(), file));
                upserts.push(ShareFileRow {
                    rel_path: file.rel_path.clone(),
                    size: file.size,
                    mtime: file.mtime,
                    attributes: FileAttributes::default(),
                });
            }
        }
    }
    let paths: Vec<&Path> = to_probe
        .iter()
        .map(|(_, file)| file.path.as_path())
        .collect();
    for ((slot, _), attributes) in to_probe.iter().zip(probe_all(probe, &paths)) {
        if let Some(row) = upserts.get_mut(*slot) {
            row.attributes = attributes;
        }
    }
    let removed: Vec<String> = known
        .keys()
        .filter(|rel| !seen.contains(**rel))
        // Whatever could not be read this time is not gone, only unseen.
        .filter(|rel| !unread.iter().any(|path| covers(path, rel)))
        .map(|rel| (*rel).to_owned())
        .collect();
    report.removed = removed.len();
    Ok(ScanOutcome {
        upserts,
        removed,
        report,
    })
}

/// Probes files on every core; results come back in input order.
fn probe_all(probe: &dyn AttributeProbe, paths: &[&Path]) -> Vec<FileAttributes> {
    let mut results = vec![FileAttributes::default(); paths.len()];
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(paths.len());
    if threads <= 1 {
        for (result, path) in results.iter_mut().zip(paths) {
            *result = probe.probe(path);
        }
        return results;
    }
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = paths.get(index) else { break };
                        done.push((index, probe.probe(path)));
                    }
                    done
                })
            })
            .collect();
        for worker in workers {
            // A probe that panicked leaves its files without attributes.
            for (index, attributes) in worker.join().unwrap_or_default() {
                if let Some(slot) = results.get_mut(index) {
                    *slot = attributes;
                }
            }
        }
    });
    results
}

/// Whether an unreadable `path` (`""` for the root, `dir/` for a folder, the plain path for a
/// single entry) stands for the known file `rel`.
fn covers(path: &str, rel: &str) -> bool {
    path.is_empty() || rel == path || (path.ends_with('/') && rel.starts_with(path))
}

/// Every file below `root`, and the paths that could not be read (see [`covers`]). Symlinked
/// folders are not followed (a loop would never end); symlinked files are shared as the file they
/// point to, if [`ScanFilters::allows_link`] says so.
fn walk(
    root: &Path,
    filters: &ScanFilters,
    canonical_roots: &[PathBuf],
    report: &mut ScanReport,
) -> Result<(Vec<Found>, Vec<String>), ShareError> {
    let first = fs::read_dir(root).map_err(|source| ShareError::Root {
        path: root.to_owned(),
        source,
    })?;
    let mut found = Vec::new();
    let mut unread: Vec<String> = Vec::new();
    let mut pending = vec![(first, String::new())];
    while let Some((entries, prefix)) = pending.pop() {
        for entry in entries {
            let Ok(entry) = entry else {
                unread.push(prefix.clone());
                report.skipped += 1;
                continue;
            };
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str().filter(|name| !name.contains('\\')) else {
                report.skipped += 1;
                continue;
            };
            let path = entry.path();
            if filters.skips(name, &path) {
                report.skipped += 1;
                continue;
            }
            let rel_path = format!("{prefix}{name}");
            let Ok(file_type) = entry.file_type() else {
                unread.push(rel_path.clone());
                unread.push(format!("{rel_path}/"));
                report.skipped += 1;
                continue;
            };
            if file_type.is_dir() {
                match fs::read_dir(&path) {
                    Ok(children) => pending.push((children, format!("{rel_path}/"))),
                    Err(_) => {
                        unread.push(format!("{rel_path}/"));
                        report.skipped += 1;
                    }
                }
                continue;
            }
            if file_type.is_symlink() && !filters.allows_link(&path, canonical_roots) {
                report.skipped += 1;
                continue;
            }
            // `metadata` follows a symlink; a link to a folder is not a file.
            let Ok(metadata) = fs::metadata(&path) else {
                unread.push(rel_path.clone());
                report.skipped += 1;
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let mtime = metadata.modified().ok().map_or(0, |time| {
                time.duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
                    i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
                })
            });
            found.push(Found {
                rel_path,
                path,
                size: metadata.len(),
                mtime,
            });
        }
    }
    Ok((found, unread))
}
