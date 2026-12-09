// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Search latency on a synthetic 200 000-file share. Run with
//! `cargo bench -p orf-core --bench share_search`.

// A measuring tool, not engine code: indexing into its own constant tables is fine here.
#![allow(clippy::indexing_slicing)]

use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use orf_core::shares::{PermissionLevel, Query, Reveal, ShareTable, TableFile};
use orf_core::store::FileAttributes;

const FILES: usize = 200_000;

const ARTISTS: &[&str] = &[
    "Aphex Twin",
    "Boards of Canada",
    "Burial",
    "Enya",
    "Four Tet",
    "Moby",
    "Portishead",
    "Radiohead",
    "Röyksopp",
    "Sigur Rós",
    "Tortoise",
    "Autechre",
    "Massive Attack",
    "Bonobo",
];
const WORDS: &[&str] = &[
    "blue", "monday", "night", "river", "ghost", "light", "dream", "echo", "silver", "winter",
    "garden", "signal", "memory", "velvet", "static", "ocean", "mirror", "paper", "shadow",
    "glass",
];

/// A tiny deterministic generator, so every run searches the same share.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % bound
    }
}

fn build() -> ShareTable {
    let mut rng = Lcg(42);
    let mut table = ShareTable::new();
    for i in 0..FILES {
        let artist = ARTISTS[rng.next(ARTISTS.len())];
        let album = format!(
            "{} {} ({})",
            WORDS[rng.next(WORDS.len())],
            WORDS[rng.next(WORDS.len())],
            1990 + rng.next(35)
        );
        let track = format!(
            "{:02} {} {} {}",
            1 + i % 14,
            WORDS[rng.next(WORDS.len())],
            WORDS[rng.next(WORDS.len())],
            i
        );
        let extension = ["flac", "mp3", "mp3", "ogg", "m4a"][rng.next(5)];
        let level = match rng.next(10) {
            0 => PermissionLevel::Buddy,
            1 => PermissionLevel::Trusted,
            _ => PermissionLevel::Public,
        };
        let virtual_path = format!("Music\\{artist}\\{album}\\{track}.{extension}");
        table.insert(TableFile {
            real_path: PathBuf::from(virtual_path.replace('\\', "/")),
            virtual_path,
            size: 4_000_000 + (i as u64 % 1000),
            attributes: FileAttributes {
                bitrate: Some(320),
                duration: Some(200),
                ..FileAttributes::default()
            },
            level,
        });
    }
    table
}

fn measure(table: &ShareTable, label: &str, query: &str, limit: usize) {
    let query = Query::parse(query);
    let level = PermissionLevel::Public;
    let reveal = Reveal {
        buddy: true,
        trusted: false,
    };
    for _ in 0..20 {
        black_box(table.search(&query, level, reveal, limit));
    }
    let mut samples: Vec<Duration> = (0..500)
        .map(|_| {
            let start = Instant::now();
            let hits = table.search(black_box(&query), level, reveal, limit);
            let elapsed = start.elapsed();
            black_box(hits);
            elapsed
        })
        .collect();
    samples.sort();
    let hits = table.search(&query, level, reveal, limit).len();
    println!(
        "{label:<46} {hits:>4} hits   p50 {:>9.1?}   p99 {:>9.1?}   max {:>9.1?}",
        samples[samples.len() / 2],
        samples[samples.len() * 99 / 100],
        samples[samples.len() - 1],
    );
}

fn main() {
    let start = Instant::now();
    let table = build();
    println!(
        "indexed {} files in {} folders in {:.2?}",
        table.len(),
        table.folder_count(),
        start.elapsed()
    );
    println!("(limit 150 results, like Nicotine+'s default; 500 runs each)");
    measure(&table, "one common word: mp3", "mp3", 150);
    measure(&table, "two words: aphex twin", "aphex twin", 150);
    measure(
        &table,
        "three words: radiohead blue monday",
        "radiohead blue monday",
        150,
    );
    measure(&table, "rare word: 199999", "199999", 150);
    measure(&table, "no match: aphex zzzz", "aphex zzzz", 150);
    measure(
        &table,
        "common words, excluded: mp3 -blue -night",
        "mp3 -blue -night",
        150,
    );
    measure(&table, "partial: flac *ilver", "flac *ilver", 150);
    measure(&table, "phrase: \"silver glass\"", "\"silver glass\"", 150);
    measure(&table, "worst case, no limit: blue", "blue", usize::MAX);
}
