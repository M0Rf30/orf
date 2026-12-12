// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The in-memory index: files, a word index over their virtual paths, and the folder tree.
//!
//! Files get a `u32` id when they are inserted and keep it until removed; ids only grow, so every
//! posting list is sorted and appending a file is a `push`. Removing files is batched (one pass
//! over the lists of the words involved), and when more than half the slots are dead the whole
//! table is rebuilt.

use std::collections::{BTreeMap, HashMap, HashSet};

use soulseek_rs::{ResolvedFile, SharedDirectory, SharedFileEntry, SharedFileHit, SharesListing};

use super::words::{Query, words};
use super::{PermissionLevel, Reveal};
use crate::store::FileAttributes;

/// The `(code, value)` pairs peers read a file's audio properties from: 0 bitrate, 1 duration,
/// 2 VBR (lossy files only), 4 sample rate, 5 bit depth.
fn wire_attributes(attributes: &FileAttributes) -> Vec<(u32, u32)> {
    let mut pairs = Vec::with_capacity(5);
    if let Some(bitrate) = attributes.bitrate {
        pairs.push((0, bitrate));
    }
    if let Some(duration) = attributes.duration {
        pairs.push((1, duration));
    }
    if attributes.bitrate.is_some() {
        pairs.push((2, u32::from(attributes.vbr)));
    }
    if let Some(sample_rate) = attributes.sample_rate {
        pairs.push((4, sample_rate));
    }
    if let Some(bit_depth) = attributes.bit_depth {
        pairs.push((5, bit_depth));
    }
    pairs
}

/// A file as the table keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableFile {
    /// What peers see: `Root\folder\name.ext`.
    pub virtual_path: String,
    /// Where it lives on disk.
    pub real_path: std::path::PathBuf,
    pub size: u64,
    pub attributes: FileAttributes,
    pub level: PermissionLevel,
}

impl TableFile {
    fn name(&self) -> &str {
        self.virtual_path
            .rsplit_once('\\')
            .map_or(self.virtual_path.as_str(), |(_, name)| name)
    }

    fn folder(&self) -> &str {
        self.virtual_path
            .rsplit_once('\\')
            .map_or("", |(folder, _)| folder)
    }
}

/// The share index. See the [module](self) docs.
#[derive(Debug, Default)]
pub struct ShareTable {
    files: Vec<Option<TableFile>>,
    live: usize,
    words: HashMap<Box<str>, Vec<u32>>,
    by_path: HashMap<Box<str>, u32>,
    by_lower_path: HashMap<Box<str>, u32>,
    /// Lowercase paths shared by more than one file, so a removal knows to look for a survivor.
    case_twins: HashSet<Box<str>>,
    folders: BTreeMap<Box<str>, Vec<u32>>,
}

impl ShareTable {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many files are indexed.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.live
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// How many folders hold at least one file.
    #[must_use]
    pub fn folder_count(&self) -> usize {
        self.folders.len()
    }

    /// Adds a file, or updates it in place when its virtual path is already indexed.
    pub fn insert(&mut self, file: TableFile) {
        if let Some(&id) = self.by_path.get(file.virtual_path.as_str()) {
            if let Some(slot) = self.files.get_mut(id as usize) {
                *slot = Some(file);
            }
            return;
        }
        let Ok(id) = u32::try_from(self.files.len()) else {
            return; // four billion files: not a share, a filesystem
        };
        let lower = file.virtual_path.to_lowercase();
        for word in distinct_words(&lower) {
            self.words.entry(word.into()).or_default().push(id);
        }
        self.by_path.insert(file.virtual_path.as_str().into(), id);
        match self.by_lower_path.entry(lower.as_str().into()) {
            std::collections::hash_map::Entry::Occupied(_) => {
                self.case_twins.insert(lower.as_str().into());
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(id);
            }
        }
        self.folders
            .entry(file.folder().into())
            .or_default()
            .push(id);
        self.files.push(Some(file));
        self.live += 1;
    }

    /// Removes the files with these virtual paths; unknown paths are ignored.
    pub fn remove_paths<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) {
        let ids: HashSet<u32> = paths
            .into_iter()
            .filter_map(|path| self.by_path.get(path).copied())
            .collect();
        self.remove_ids(&ids);
    }

    /// Removes every file whose virtual path starts with `prefix` (a root's name and a
    /// backslash).
    pub fn remove_prefix(&mut self, prefix: &str) {
        let ids: HashSet<u32> = self
            .files
            .iter()
            .enumerate()
            .filter_map(|(id, file)| {
                let file = file.as_ref()?;
                file.virtual_path
                    .starts_with(prefix)
                    .then(|| u32::try_from(id).ok())?
            })
            .collect();
        self.remove_ids(&ids);
    }

    fn remove_ids(&mut self, ids: &HashSet<u32>) {
        if ids.is_empty() {
            return;
        }
        let mut touched_words: HashSet<String> = HashSet::new();
        let mut touched_folders: HashSet<String> = HashSet::new();
        let mut orphaned_lowers: HashSet<String> = HashSet::new();
        for &id in ids {
            let Some(file) = self.files.get_mut(id as usize).and_then(Option::take) else {
                continue;
            };
            self.live -= 1;
            self.by_path.remove(file.virtual_path.as_str());
            let lower = file.virtual_path.to_lowercase();
            if self.by_lower_path.get(lower.as_str()) == Some(&id) {
                self.by_lower_path.remove(lower.as_str());
                if self.case_twins.contains(lower.as_str()) {
                    orphaned_lowers.insert(lower.clone());
                }
            }
            touched_folders.insert(file.folder().to_owned());
            touched_words.extend(distinct_words(&lower).map(str::to_owned));
        }
        if !orphaned_lowers.is_empty() {
            // Re-point the case-insensitive entry at a file that is still there.
            for (id, file) in self.files.iter().enumerate() {
                let Some(file) = file else { continue };
                let lower = file.virtual_path.to_lowercase();
                if orphaned_lowers.contains(lower.as_str())
                    && !self.by_lower_path.contains_key(lower.as_str())
                    && let Ok(id) = u32::try_from(id)
                {
                    self.by_lower_path.insert(lower.into(), id);
                }
            }
            self.case_twins.retain(|lower| {
                !orphaned_lowers.contains(&**lower) || self.by_lower_path.contains_key(&**lower)
            });
        }
        for word in touched_words {
            if let Some(list) = self.words.get_mut(word.as_str()) {
                list.retain(|id| !ids.contains(id));
                if list.is_empty() {
                    self.words.remove(word.as_str());
                }
            }
        }
        for folder in touched_folders {
            if let Some(list) = self.folders.get_mut(folder.as_str()) {
                list.retain(|id| !ids.contains(id));
                if list.is_empty() {
                    self.folders.remove(folder.as_str());
                }
            }
        }
        if self.files.len() > 4096 && self.files.len() > self.live * 2 {
            self.compact();
        }
    }

    /// Rebuilds the table without the dead slots.
    fn compact(&mut self) {
        let files = std::mem::take(&mut self.files);
        *self = Self::new();
        for file in files.into_iter().flatten() {
            self.insert(file);
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    fn file(&self, id: u32) -> Option<&TableFile> {
        self.files.get(id as usize)?.as_ref()
    }

    fn visible(file: &TableFile, level: PermissionLevel, reveal: Reveal) -> Option<bool> {
        if file.level <= level {
            Some(false)
        } else if reveal.shows(file.level) {
            Some(true)
        } else {
            None
        }
    }

    /// Files matching `query` that a user at `level` can see, or see locked when `reveal` says
    /// so; at most `limit`, sorted by path.
    #[must_use]
    pub fn search(
        &self,
        query: &Query,
        level: PermissionLevel,
        reveal: Reveal,
        limit: usize,
    ) -> Vec<SharedFileHit> {
        if limit == 0 || !query.is_searchable() {
            return Vec::new();
        }
        let mut included: Vec<&Vec<u32>> = Vec::with_capacity(query.included.len());
        for word in &query.included {
            match self.words.get(word.as_str()) {
                Some(list) => included.push(list),
                None => return Vec::new(),
            }
        }
        included.sort_by_key(|list| list.len());
        let Some((driver, rest)) = included.split_first() else {
            return Vec::new();
        };
        let excluded: Vec<&Vec<u32>> = query
            .excluded
            .iter()
            .filter_map(|word| self.words.get(word.as_str()))
            .collect();
        let needs_text = !query.partial.is_empty()
            || !query.phrases.is_empty()
            || !query.excluded_phrases.is_empty();

        let mut hits = Vec::new();
        for &id in *driver {
            if !rest.iter().all(|list| list.binary_search(&id).is_ok())
                || excluded.iter().any(|list| list.binary_search(&id).is_ok())
            {
                continue;
            }
            let Some(file) = self.file(id) else { continue };
            let Some(locked) = Self::visible(file, level, reveal) else {
                continue;
            };
            if needs_text && !text_matches(&file.virtual_path, query) {
                continue;
            }
            hits.push(SharedFileHit {
                virtual_path: file.virtual_path.clone(),
                size: file.size,
                attributes: wire_attributes(&file.attributes),
                locked,
            });
            if hits.len() >= limit {
                break;
            }
        }
        hits.sort_by(|a, b| a.virtual_path.cmp(&b.virtual_path));
        hits
    }

    /// Every folder a user at `level` can see (or see locked), with its files.
    #[must_use]
    pub fn listing(&self, level: PermissionLevel, reveal: Reveal) -> SharesListing {
        let mut listing = SharesListing::default();
        for (folder, ids) in &self.folders {
            self.add_folder(&mut listing, folder, ids, level, reveal);
        }
        listing
    }

    /// One folder, by its virtual path (case-insensitively when the exact name is unknown);
    /// `None` when there is no such folder or nothing in it is visible.
    #[must_use]
    pub fn folder(
        &self,
        folder: &str,
        level: PermissionLevel,
        reveal: Reveal,
    ) -> Option<SharesListing> {
        let folder = folder.trim_end_matches('\\');
        let (name, ids) = self.folders.get_key_value(folder).or_else(|| {
            let lower = folder.to_lowercase();
            self.folders
                .iter()
                .find(|(name, _)| name.to_lowercase() == lower)
        })?;
        let mut listing = SharesListing::default();
        self.add_folder(&mut listing, name, ids, level, reveal);
        (!listing.directories.is_empty() || !listing.locked_directories.is_empty())
            .then_some(listing)
    }

    fn add_folder(
        &self,
        listing: &mut SharesListing,
        folder: &str,
        ids: &[u32],
        level: PermissionLevel,
        reveal: Reveal,
    ) {
        let mut open = Vec::new();
        let mut locked = Vec::new();
        for file in ids.iter().filter_map(|&id| self.file(id)) {
            let entry = SharedFileEntry {
                name: file.name().to_owned(),
                size: file.size,
                attributes: wire_attributes(&file.attributes),
            };
            match Self::visible(file, level, reveal) {
                Some(false) => open.push(entry),
                Some(true) => locked.push(entry),
                None => {}
            }
        }
        for (entries, into) in [
            (open, &mut listing.directories),
            (locked, &mut listing.locked_directories),
        ] {
            if !entries.is_empty() {
                let mut files = entries;
                files.sort_by(|a, b| a.name.cmp(&b.name));
                into.push(SharedDirectory {
                    name: folder.to_owned(),
                    files,
                });
            }
        }
    }

    /// The file a user at `level` may download under this virtual path. Falls back to a
    /// case-insensitive match, as peers sometimes lowercase paths.
    #[must_use]
    pub fn resolve(&self, virtual_path: &str, level: PermissionLevel) -> Option<ResolvedFile> {
        let file = self.get(virtual_path)?;
        (file.level <= level).then(|| ResolvedFile {
            real_path: file.real_path.clone(),
            size: file.size,
        })
    }

    /// The file under this virtual path, matching case-insensitively when the exact name is
    /// unknown.
    #[must_use]
    pub fn get(&self, virtual_path: &str) -> Option<&TableFile> {
        let id = self
            .by_path
            .get(virtual_path)
            .or_else(|| self.by_lower_path.get(virtual_path.to_lowercase().as_str()))?;
        self.file(*id)
    }

    /// Every file, in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &TableFile> {
        self.files.iter().flatten()
    }
}

fn distinct_words(lower: &str) -> impl Iterator<Item = &str> {
    let mut seen: Vec<&str> = Vec::new();
    words(lower).filter(move |word| {
        if seen.contains(word) {
            false
        } else {
            seen.push(word);
            true
        }
    })
}

/// The checks the word lists cannot make: partial words and phrases.
fn text_matches(virtual_path: &str, query: &Query) -> bool {
    let lower = virtual_path.to_lowercase();
    let file_words: Vec<&str> = words(&lower).collect();
    let has_phrase = |phrase: &[String]| {
        file_words
            .windows(phrase.len())
            .any(|window| window.iter().zip(phrase).all(|(a, b)| a == b))
    };
    query
        .partial
        .iter()
        .all(|part| file_words.iter().any(|word| word.contains(part.as_str())))
        && query.phrases.iter().all(|phrase| has_phrase(phrase))
        && !query
            .excluded_phrases
            .iter()
            .any(|phrase| has_phrase(phrase))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn file(path: &str, level: PermissionLevel) -> TableFile {
        TableFile {
            virtual_path: path.to_owned(),
            real_path: PathBuf::from("/real").join(path.replace('\\', "/")),
            size: 100,
            attributes: FileAttributes::default(),
            level,
        }
    }

    fn table(paths: &[&str]) -> ShareTable {
        let mut table = ShareTable::new();
        for path in paths {
            table.insert(file(path, PermissionLevel::Public));
        }
        table
    }

    fn find(table: &ShareTable, query: &str) -> Vec<String> {
        table
            .search(
                &Query::parse(query),
                PermissionLevel::Public,
                Reveal::default(),
                100,
            )
            .into_iter()
            .map(|hit| hit.virtual_path)
            .collect()
    }

    #[test]
    fn every_term_must_be_a_word_of_the_path() {
        let table = table(&[
            "Music\\Enya\\Watermark\\01 Orinoco Flow.flac",
            "Music\\Enya\\Shepherd Moons\\01 Caribbean Blue.flac",
            "Music\\Moby\\Play\\01 Honey.mp3",
        ]);
        assert_eq!(find(&table, "enya blue").len(), 1);
        assert_eq!(find(&table, "ENYA").len(), 2);
        // Whole words only: "orin" is not a word of any path.
        assert!(find(&table, "orin").is_empty());
        assert!(find(&table, "enya nothing").is_empty());
        assert_eq!(find(&table, "flac 01").len(), 2);
    }

    #[test]
    fn partial_terms_match_inside_words_but_do_not_start_a_search() {
        let table = table(&["a\\Orinoco Flow.flac", "a\\Marble Halls.flac"]);
        assert_eq!(find(&table, "flac *rino"), ["a\\Orinoco Flow.flac"]);
        assert_eq!(find(&table, "flac *o").len(), 1);
        assert!(find(&table, "*rino").is_empty());
    }

    #[test]
    fn excluded_words_and_phrases_remove_results() {
        let table = table(&[
            "a\\Song (live).mp3",
            "a\\Song (studio).mp3",
            "a\\Song live at the bbc.mp3",
        ]);
        assert_eq!(find(&table, "song -live"), ["a\\Song (studio).mp3"]);
        assert_eq!(
            find(&table, "song -\"live at\""),
            ["a\\Song (live).mp3", "a\\Song (studio).mp3"]
        );
        // An excluded word nobody has changes nothing.
        assert_eq!(find(&table, "song -zzz").len(), 3);
    }

    #[test]
    fn phrases_need_their_words_adjacent_and_in_order() {
        let table = table(&[
            "a\\blue monday.mp3",
            "a\\monday blue.mp3",
            "a\\blue new monday.mp3",
        ]);
        assert_eq!(find(&table, "\"blue monday\""), ["a\\blue monday.mp3"]);
        assert_eq!(find(&table, "blue monday").len(), 3);
    }

    #[test]
    fn folder_names_are_searchable_but_the_extension_is_a_word_too() {
        let table = table(&["Music\\Aphex Twin\\Drukqs\\Avril 14th.mp3"]);
        assert_eq!(find(&table, "drukqs mp3").len(), 1);
        assert_eq!(find(&table, "aphex twin avril").len(), 1);
    }

    #[test]
    fn the_limit_caps_results_and_results_come_back_sorted() {
        let paths: Vec<String> = (0..50)
            .rev()
            .map(|i| format!("m\\track {i:02}.mp3"))
            .collect();
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let table = table(&refs);
        let hits = table.search(
            &Query::parse("track"),
            PermissionLevel::Public,
            Reveal::default(),
            10,
        );
        assert_eq!(hits.len(), 10);
        assert!(
            hits.windows(2)
                .all(|pair| pair[0].virtual_path < pair[1].virtual_path)
        );
        assert!(
            table
                .search(
                    &Query::parse("track"),
                    PermissionLevel::Public,
                    Reveal::default(),
                    0
                )
                .is_empty()
        );
    }

    #[test]
    fn levels_hide_files_and_reveal_shows_them_locked() {
        let mut table = ShareTable::new();
        table.insert(file("p\\song public.mp3", PermissionLevel::Public));
        table.insert(file("b\\song buddy.mp3", PermissionLevel::Buddy));
        table.insert(file("t\\song trusted.mp3", PermissionLevel::Trusted));
        let query = Query::parse("song");
        let count = |level, reveal| {
            table
                .search(&query, level, reveal, 10)
                .into_iter()
                .map(|hit| (hit.virtual_path.chars().next().unwrap_or('?'), hit.locked))
                .collect::<Vec<_>>()
        };
        let none = Reveal::default();
        assert_eq!(count(PermissionLevel::Public, none), [('p', false)]);
        assert_eq!(
            count(PermissionLevel::Buddy, none),
            [('b', false), ('p', false)]
        );
        assert_eq!(
            count(PermissionLevel::Trusted, none),
            [('b', false), ('p', false), ('t', false)]
        );
        let reveal = Reveal {
            buddy: true,
            trusted: true,
        };
        assert_eq!(
            count(PermissionLevel::Public, reveal),
            [('b', true), ('p', false), ('t', true)]
        );
        let only_buddy = Reveal {
            buddy: true,
            trusted: false,
        };
        assert_eq!(
            count(PermissionLevel::Public, only_buddy),
            [('b', true), ('p', false)]
        );
    }

    #[test]
    fn resolving_honours_the_level_and_ignores_case_when_the_exact_path_is_unknown() {
        let mut table = ShareTable::new();
        table.insert(file("Music\\Song.mp3", PermissionLevel::Public));
        table.insert(file("Secret\\Song.mp3", PermissionLevel::Buddy));
        let found = table
            .resolve("Music\\Song.mp3", PermissionLevel::Public)
            .unwrap();
        assert_eq!(found.real_path, PathBuf::from("/real/Music/Song.mp3"));
        assert!(
            table
                .resolve("music\\song.MP3", PermissionLevel::Public)
                .is_some()
        );
        assert!(
            table
                .resolve("Secret\\Song.mp3", PermissionLevel::Public)
                .is_none()
        );
        assert!(
            table
                .resolve("Secret\\Song.mp3", PermissionLevel::Buddy)
                .is_some()
        );
        assert!(
            table
                .resolve("Music\\Nope.mp3", PermissionLevel::Trusted)
                .is_none()
        );
    }

    #[test]
    fn a_listing_groups_files_by_folder_and_separates_locked_ones() {
        let mut table = ShareTable::new();
        table.insert(file("M\\A\\2.mp3", PermissionLevel::Public));
        table.insert(file("M\\A\\1.mp3", PermissionLevel::Public));
        table.insert(file("M\\A\\3.mp3", PermissionLevel::Buddy));
        table.insert(file("M\\B\\x.mp3", PermissionLevel::Trusted));
        let listing = table.listing(
            PermissionLevel::Public,
            Reveal {
                buddy: true,
                trusted: false,
            },
        );
        assert_eq!(listing.directories.len(), 1);
        assert_eq!(listing.directories[0].name, "M\\A");
        let names: Vec<_> = listing.directories[0]
            .files
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(names, ["1.mp3", "2.mp3"]);
        assert_eq!(listing.locked_directories.len(), 1);
        assert_eq!(listing.locked_directories[0].files[0].name, "3.mp3");
        let buddy = table.listing(PermissionLevel::Buddy, Reveal::default());
        assert_eq!(buddy.directories[0].files.len(), 3);
        assert!(buddy.locked_directories.is_empty());
    }

    #[test]
    fn one_folder_by_name_with_nothing_visible_is_none() {
        let mut table = ShareTable::new();
        table.insert(file("M\\Open\\a.mp3", PermissionLevel::Public));
        table.insert(file("M\\Closed\\b.mp3", PermissionLevel::Trusted));
        let reveal = Reveal::default();
        assert!(
            table
                .folder("M\\Open", PermissionLevel::Public, reveal)
                .is_some()
        );
        assert!(
            table
                .folder("m\\open\\", PermissionLevel::Public, reveal)
                .is_some()
        );
        assert!(
            table
                .folder("M\\Closed", PermissionLevel::Public, reveal)
                .is_none()
        );
        assert!(
            table
                .folder("M\\Nope", PermissionLevel::Trusted, reveal)
                .is_none()
        );
        assert!(
            table
                .folder("M\\Closed", PermissionLevel::Trusted, reveal)
                .is_some()
        );
    }

    #[test]
    fn removal_clears_every_lookup_and_reinserting_updates_in_place() {
        let mut table = table(&["a\\one two.mp3", "a\\one three.mp3", "b\\four.mp3"]);
        table.remove_paths(["a\\one two.mp3", "unknown"]);
        assert_eq!(table.len(), 2);
        assert_eq!(find(&table, "one"), ["a\\one three.mp3"]);
        assert!(find(&table, "two").is_empty());
        assert!(
            table
                .resolve("a\\one two.mp3", PermissionLevel::Trusted)
                .is_none()
        );
        // Same path again: updated, not duplicated.
        let mut changed = file("a\\one three.mp3", PermissionLevel::Public);
        changed.size = 999;
        table.insert(changed);
        assert_eq!(table.len(), 2);
        assert_eq!(
            table.search(
                &Query::parse("three"),
                PermissionLevel::Public,
                Reveal::default(),
                5
            )[0]
            .size,
            999
        );
        table.remove_prefix("a\\");
        assert_eq!(table.len(), 1);
        assert_eq!(table.folder_count(), 1);
    }

    #[test]
    fn heavy_removal_compacts_without_losing_files() {
        let mut table = ShareTable::new();
        for i in 0..6000 {
            table.insert(file(
                &format!("m\\f{i}\\song {i}.mp3"),
                PermissionLevel::Public,
            ));
        }
        let doomed: Vec<String> = (0..5000)
            .map(|i| format!("m\\f{i}\\song {i}.mp3"))
            .collect();
        table.remove_paths(doomed.iter().map(String::as_str));
        assert_eq!(table.len(), 1000);
        assert_eq!(table.files.len(), 1000, "compaction dropped the dead slots");
        assert_eq!(find(&table, "song 5999"), ["m\\f5999\\song 5999.mp3"]);
        assert!(find(&table, "song 10").is_empty());
        assert_eq!(find(&table, "mp3").len(), 100);
    }
}
