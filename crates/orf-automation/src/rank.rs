// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Ranking: the folders a search found, each scored criterion by criterion, so the choice is
//! never a black box.
//!
//! The points a usable folder can earn, 115 in all:
//!
//! | Criterion | Points |
//! |---|---|
//! | `format` | up to 40: `40 × (formats left from this one) / formats`, so the first listed format earns 40 |
//! | `bitrate` | up to 15: lossy `15 × average kbit/s / 320` (capped at 320); lossless 12, 14 above 16 bits, 15 above 16 bits and 48 kHz |
//! | `tracks` | 20 when the count is the release's; an open want earns none |
//! | `durations` | up to 20: `20 × tracks whose duration is within tolerance / tracks` |
//! | `slot` | 10 for a free upload slot |
//! | `speed` | up to 10 on a log scale: none at 16 KiB/s or less, all at 4 MiB/s or more |
//! | `history` | +3 per earlier delivery (at most +10), −5 per earlier failure (at most −15) |

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use orf_api::v1::{CandidateFile, CandidateState, ScorePoint};
use orf_api::{SearchResponse, SharedFile};
use orf_core::settings::AutomationSettings;
use orf_core::store::{CandidateRecord, Delivery};

use crate::Expected;

/// At most this many candidates are kept per job, rejected ones included.
pub const MAX_KEPT: usize = 50;

const FORMAT_POINTS: i32 = 40;
const BITRATE_POINTS: i32 = 15;
const TRACKS_POINTS: i32 = 20;
const DURATION_POINTS: i32 = 20;
const SLOT_POINTS: i32 = 10;
const SPEED_POINTS: i32 = 10;
/// The bitrate that earns every bitrate point.
const TOP_BITRATE: u32 = 320;
/// Upload speeds, bytes per second, that earn none and all of the speed points.
const SLOW_SPEED: f64 = 16.0 * 1024.0;
const FAST_SPEED: f64 = 4.0 * 1024.0 * 1024.0;

const AUDIO: &[&str] = &[
    "flac", "alac", "wav", "aiff", "aif", "ape", "wv", "mp3", "ogg", "opus", "m4a", "aac", "wma",
    "mpc",
];
const LOSSLESS: &[&str] = &["flac", "alac", "wav", "aiff", "aif", "ape", "wv"];

/// Groups the responses' files by (user, remote folder), keeps the audio files, scores each
/// folder against `expected` and the settings, and returns them best first with ranks from 1:
/// usable candidates by score (ties: free slot, then upload speed, then user name), then the
/// rejected ones, at most [`MAX_KEPT`] in all. Every candidate is `Pending`.
///
/// Criteria (`ScorePoint::criterion`, points, and when the folder is rejected instead):
/// - `format`: the folder's main format by extension, by its place in `settings.formats`;
///   rejected when it is in none of them.
/// - `bitrate`: lossy files below `settings.min_bitrate` reject the folder; higher bitrate and
///   lossless bit depth / sample rate add points.
/// - `tracks`: audio files against `expected.tracks` (`"22 ≠ 9 tracks"` rejects); an open
///   want takes any count above zero.
/// - `durations`: files in path order against the expected tracks, within
///   `settings.duration_tolerance_secs`; one out of it rejects (`"track 3: 4:12 ≠ 3:58"`);
///   files without a duration add nothing.
/// - `slot`: a free upload slot adds points.
/// - `speed`: the peer's upload speed adds points on a log scale.
/// - `history`: `history(user)` successes add, failures take away.
/// - Files whose path contains one of `settings.excluded_phrases` (case-insensitive) are
///   dropped before anything else.
///
/// The main format is the one most of the folder's audio files have (a tie goes to the one
/// listed first in `settings.formats`); the candidate keeps only the files in it, in path
/// order with numbers compared as numbers (`2` before `10`). The reason a folder is rejected
/// is the first criterion that rejects it, in the order above.
///
/// Multi-disc uploads: a user often shares one release as sibling folders, one per disc
/// (`Album\CD1`, `Album\CD 2`, `Album\Disc 1 - Title`, `Album\Disk2`: `cd`, `disc` or `disk`
/// in any case, a number, and optionally a title). When two or more such folders with
/// different numbers share a parent, and `expected` has more than one disc or is an open want,
/// they are also scored as one candidate whose `directory` is the parent and whose files go
/// disc by disc, then in path order. The single disc folders stay candidates too, except those
/// rejected for their track count, which only adds noise next to the whole set.
#[must_use]
pub fn rank(
    responses: &[SearchResponse],
    expected: &Expected,
    settings: &AutomationSettings,
    history: &dyn Fn(&str) -> Delivery,
) -> Vec<CandidateRecord> {
    let excluded: Vec<String> = settings
        .excluded_phrases
        .iter()
        .map(|phrase| phrase.trim().to_lowercase())
        .filter(|phrase| !phrase.is_empty())
        .collect();
    let formats: Vec<String> = settings
        .formats
        .iter()
        .map(|format| format.trim().trim_start_matches('.').to_ascii_lowercase())
        .collect();

    let mut folders: BTreeMap<(&str, &str), Folder<'_>> = BTreeMap::new();
    for response in responses {
        for file in &response.files {
            let Some((directory, name)) = file.path.rsplit_once('\\') else {
                continue;
            };
            if extension(name).is_none_or(|ext| !AUDIO.contains(&ext.as_str())) {
                continue;
            }
            let lowered = file.path.to_lowercase();
            if excluded.iter().any(|phrase| lowered.contains(phrase)) {
                continue;
            }
            folders
                .entry((response.user.as_str(), directory))
                .or_insert_with(|| Folder {
                    user: &response.user,
                    directory,
                    free_slot: response.free_slot,
                    upload_speed: response.upload_speed,
                    files: Vec::new(),
                    in_set: false,
                })
                .files
                .push(file);
        }
    }

    let several_discs = expected.is_open() || expected.tracks.iter().any(|track| track.disc > 1);
    let sets = if several_discs {
        disc_sets(&mut folders)
    } else {
        Vec::new()
    };
    let mut scored: Vec<Scored> = folders
        .into_values()
        .chain(sets)
        .map(|folder| score(folder, expected, settings, &formats, history))
        .filter(|scored| !(scored.in_set && scored.count_mismatch))
        .collect();
    scored.sort_by(compare);
    scored.truncate(MAX_KEPT);
    scored
        .into_iter()
        .zip(1..)
        .map(|(scored, rank)| CandidateRecord {
            rank,
            ..scored.record
        })
        .collect()
}

struct Folder<'a> {
    user: &'a str,
    directory: &'a str,
    free_slot: bool,
    upload_speed: u32,
    files: Vec<&'a SharedFile>,
    /// A disc folder that is part of a set also offered whole.
    in_set: bool,
}

/// The sets of sibling disc folders in `folders` (same user, same parent, at least two
/// different disc numbers) as one folder each, files disc by disc. The folders they are made
/// of are marked `in_set`.
fn disc_sets<'a>(folders: &mut BTreeMap<(&'a str, &'a str), Folder<'a>>) -> Vec<Folder<'a>> {
    let mut parents: BTreeMap<(&'a str, &'a str), Vec<(u32, &'a str)>> = BTreeMap::new();
    for &(user, directory) in folders.keys() {
        if let Some((parent, name)) = directory.rsplit_once('\\')
            && let Some(disc) = disc_number(name)
        {
            parents
                .entry((user, parent))
                .or_default()
                .push((disc, directory));
        }
    }
    let mut sets = Vec::new();
    for ((user, parent), mut discs) in parents {
        if discs
            .iter()
            .map(|(disc, _)| disc)
            .collect::<BTreeSet<_>>()
            .len()
            < 2
        {
            continue;
        }
        discs.sort_unstable();
        let mut set: Option<Folder<'a>> = None;
        for (_, directory) in discs {
            let Some(folder) = folders.get_mut(&(user, directory)) else {
                continue;
            };
            folder.in_set = true;
            match &mut set {
                Some(set) => set.files.extend(folder.files.iter().copied()),
                None => {
                    set = Some(Folder {
                        user,
                        directory: parent,
                        free_slot: folder.free_slot,
                        upload_speed: folder.upload_speed,
                        files: folder.files.clone(),
                        in_set: false,
                    });
                }
            }
        }
        sets.extend(set);
    }
    sets
}

/// The disc a folder name says it holds: `cd`, `disc` or `disk` in any case, optionally a
/// space, `-`, `_`, `.` or `#`, a number of one or two digits, then nothing or a title that
/// starts with something other than a letter or digit (`CD1`, `Disc 2`, `disk-03 (Bonus)`).
pub(crate) fn disc_number(folder: &str) -> Option<u32> {
    let lowered = folder.trim().to_ascii_lowercase();
    let rest = ["cd", "disc", "disk"]
        .iter()
        .find_map(|word| lowered.strip_prefix(word))?
        .trim_start_matches([' ', '-', '_', '.', '#']);
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let after = rest.strip_prefix(digits.as_str())?;
    if digits.is_empty() || digits.len() > 2 || after.starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    digits.parse().ok().filter(|disc| *disc > 0)
}

/// The disc of the folder a file path is in; 0 when it is in none.
fn disc_of_path(path: &str) -> u32 {
    path.rsplit('\\').nth(1).and_then(disc_number).unwrap_or(0)
}

struct Scored {
    record: CandidateRecord,
    /// Part of a set of disc folders that is also a candidate.
    in_set: bool,
    /// Its audio files are not as many as the release's tracks.
    count_mismatch: bool,
    free_slot: bool,
    upload_speed: u32,
}

/// Usable before rejected, then the better score, a free slot, the faster peer, the user
/// name, and the folder (so the order never depends on arrival order).
fn compare(a: &Scored, b: &Scored) -> Ordering {
    a.record
        .rejected
        .is_some()
        .cmp(&b.record.rejected.is_some())
        .then_with(|| b.record.score.cmp(&a.record.score))
        .then_with(|| b.free_slot.cmp(&a.free_slot))
        .then_with(|| b.upload_speed.cmp(&a.upload_speed))
        .then_with(|| a.record.username.cmp(&b.record.username))
        .then_with(|| a.record.directory.cmp(&b.record.directory))
}

fn score(
    mut folder: Folder<'_>,
    expected: &Expected,
    settings: &AutomationSettings,
    formats: &[String],
    history: &dyn Fn(&str) -> Delivery,
) -> Scored {
    let position = |ext: &str| formats.iter().position(|format| format == ext);

    // The main format: the most files, then the best listed, then alphabetically.
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for file in &folder.files {
        if let Some(ext) = extension(&file.path) {
            *counts.entry(ext).or_default() += 1;
        }
    }
    let main = counts
        .into_iter()
        .max_by(|(a, a_count), (b, b_count)| {
            a_count
                .cmp(b_count)
                .then_with(|| {
                    position(b)
                        .unwrap_or(usize::MAX)
                        .cmp(&position(a).unwrap_or(usize::MAX))
                })
                .then_with(|| b.cmp(a))
        })
        .map(|(ext, _)| ext)
        .unwrap_or_default();
    folder
        .files
        .retain(|file| extension(&file.path).as_deref() == Some(main.as_str()));
    // Disc by disc, then in the order a person reads the names.
    folder.files.sort_by(|a, b| {
        disc_of_path(&a.path)
            .cmp(&disc_of_path(&b.path))
            .then_with(|| natural_cmp(&a.path, &b.path))
            .then_with(|| a.path.cmp(&b.path))
    });
    folder.files.dedup_by(|a, b| a.path == b.path);
    let files = &folder.files;

    let mut reasons = Vec::new();
    let mut rejections: Vec<String> = Vec::new();

    // Format.
    let lossless = LOSSLESS.contains(&main.as_str())
        || (main == "m4a" && files.iter().any(|f| f.bit_depth.is_some()));
    let depth = files.iter().filter_map(|f| f.bit_depth).max();
    let rate = files.iter().filter_map(|f| f.sample_rate).max();
    let mut label = main.to_uppercase();
    if lossless && let (Some(depth), Some(rate)) = (depth, rate) {
        label = format!("{label} {depth}/{}", khz(rate));
    }
    let format_points = match position(&main) {
        Some(index) => {
            let listed = i32::try_from(formats.len()).unwrap_or(i32::MAX);
            let index = i32::try_from(index).unwrap_or(i32::MAX);
            FORMAT_POINTS * (listed - index) / listed
        }
        None => {
            rejections.push(format!("{} is not an accepted format", main.to_uppercase()));
            0
        }
    };
    reasons.push(point("format", format_points, label));

    // Bitrate, bit depth and sample rate.
    if lossless {
        let points = match (depth, rate) {
            (Some(depth), Some(rate)) if depth > 16 && rate > 48_000 => BITRATE_POINTS,
            (Some(depth), _) if depth > 16 => BITRATE_POINTS - 1,
            _ => BITRATE_POINTS - 3,
        };
        let detail = match (depth, rate) {
            (Some(depth), Some(rate)) => format!("{depth}-bit {} kHz", khz(rate)),
            (Some(depth), None) => format!("{depth}-bit"),
            (None, Some(rate)) => format!("{} kHz", khz(rate)),
            (None, None) => "lossless".to_owned(),
        };
        reasons.push(point("bitrate", points, detail));
    } else {
        let rates: Vec<u32> = files.iter().filter_map(|f| f.bitrate).collect();
        let lowest = rates.iter().copied().min();
        let highest = rates.iter().copied().max();
        match (lowest, highest) {
            (Some(lowest), Some(highest)) => {
                let total: u64 = rates.iter().map(|&rate| u64::from(rate)).sum();
                let average = u32::try_from(total / rates.len() as u64).unwrap_or(u32::MAX);
                let detail = if lowest == highest {
                    format!("{lowest} kbps")
                } else {
                    format!("{lowest}–{highest} kbps")
                };
                let too_low = settings.min_bitrate > 0 && lowest < settings.min_bitrate;
                let points = if too_low {
                    rejections.push(format!("{lowest} kbps < {} kbps", settings.min_bitrate));
                    0
                } else {
                    let capped = i64::from(average.min(TOP_BITRATE));
                    i32::try_from(i64::from(BITRATE_POINTS) * capped / i64::from(TOP_BITRATE))
                        .unwrap_or(0)
                };
                reasons.push(point("bitrate", points, detail));
            }
            _ => reasons.push(point("bitrate", 0, "bitrate unknown".to_owned())),
        }
    }

    // Track count.
    let count = files.len();
    let count_mismatch = !expected.is_open() && count != expected.tracks.len();
    if expected.is_open() {
        let detail = if count == 1 {
            "1 track".to_owned()
        } else {
            format!("{count} tracks")
        };
        reasons.push(point("tracks", 0, detail));
    } else {
        let wanted = expected.tracks.len();
        let points = if count == wanted {
            TRACKS_POINTS
        } else {
            rejections.push(format!("{count} ≠ {wanted} tracks"));
            0
        };
        reasons.push(point(
            "tracks",
            points,
            format!("{count} of {wanted} tracks"),
        ));

        // Durations, file by file against the track at the same place.
        if count == wanted {
            let tolerance = settings.duration_tolerance_secs;
            let mut within = 0;
            let mut checked = 0;
            let mut off = None;
            for (index, (file, track)) in files.iter().zip(&expected.tracks).enumerate() {
                let (Some(actual), Some(length)) = (file.duration, track.length) else {
                    continue;
                };
                let target = u32::try_from((length.as_millis() + 500) / 1000).unwrap_or(u32::MAX);
                checked += 1;
                if actual.abs_diff(target) <= tolerance {
                    within += 1;
                } else if off.is_none() {
                    off = Some(format!(
                        "track {}: {} ≠ {}",
                        index + 1,
                        minutes(actual),
                        minutes(target)
                    ));
                }
            }
            let detail = if checked == 0 {
                "no durations to compare".to_owned()
            } else {
                format!("{within} of {wanted} within {tolerance} s")
            };
            let points = match off {
                Some(reason) => {
                    rejections.push(reason);
                    0
                }
                None => DURATION_POINTS * within / i32::try_from(wanted).unwrap_or(i32::MAX),
            };
            reasons.push(point("durations", points, detail));
        }
    }

    // The peer.
    reasons.push(point(
        "slot",
        if folder.free_slot { SLOT_POINTS } else { 0 },
        if folder.free_slot {
            "free upload slot"
        } else {
            "no free upload slot"
        }
        .to_owned(),
    ));
    reasons.push(point(
        "speed",
        speed_points(folder.upload_speed),
        speed_text(folder.upload_speed),
    ));
    let past = history(folder.user);
    let earned = (i32::try_from(past.succeeded)
        .unwrap_or(i32::MAX)
        .saturating_mul(3))
    .min(10);
    let lost = (i32::try_from(past.failed)
        .unwrap_or(i32::MAX)
        .saturating_mul(5))
    .min(15);
    reasons.push(point(
        "history",
        earned - lost,
        format!("{} delivered, {} failed", past.succeeded, past.failed),
    ));

    let candidate_files = files.iter().map(|file| candidate_file(file)).collect();
    Scored {
        in_set: folder.in_set,
        count_mismatch,
        free_slot: folder.free_slot,
        upload_speed: folder.upload_speed,
        record: CandidateRecord {
            rank: 0,
            username: folder.user.to_owned(),
            directory: folder.directory.to_owned(),
            files: candidate_files,
            score: reasons.iter().map(|reason| reason.points).sum(),
            reasons,
            rejected: rejections.into_iter().next(),
            state: CandidateState::Pending,
            failure: None,
        },
    }
}

fn point(criterion: &str, points: i32, detail: String) -> ScorePoint {
    ScorePoint {
        criterion: criterion.to_owned(),
        points,
        detail,
    }
}

fn candidate_file(file: &SharedFile) -> CandidateFile {
    CandidateFile {
        path: file.path.clone(),
        size: file.size,
        bitrate: file.bitrate,
        duration: file.duration,
        sample_rate: file.sample_rate,
        bit_depth: file.bit_depth,
    }
}

/// The lowercase extension of a file name or path, `None` when its last name has none.
fn extension(path: &str) -> Option<String> {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    name.rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|ext| !ext.is_empty())
        .map(str::to_ascii_lowercase)
}

/// `44100` → `44.1`, `96000` → `96`.
fn khz(hz: u32) -> String {
    let fraction = format!("{:03}", hz % 1000);
    match fraction.trim_end_matches('0') {
        "" => (hz / 1000).to_string(),
        digits => format!("{}.{digits}", hz / 1000),
    }
}

/// `252` → `4:12`.
fn minutes(secs: u32) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn speed_points(bytes_per_sec: u32) -> i32 {
    let speed = f64::from(bytes_per_sec).clamp(SLOW_SPEED, FAST_SPEED);
    let share = (speed / SLOW_SPEED).ln() / (FAST_SPEED / SLOW_SPEED).ln();
    (f64::from(SPEED_POINTS) * share).round() as i32
}

fn speed_text(bytes_per_sec: u32) -> String {
    if bytes_per_sec == 0 {
        "speed unknown".to_owned()
    } else if bytes_per_sec >= 1024 * 1024 {
        format!("{:.1} MB/s", f64::from(bytes_per_sec) / (1024.0 * 1024.0))
    } else {
        format!("{} KB/s", bytes_per_sec / 1024)
    }
}

/// File names in the order a person reads them: digit runs compare as numbers, letters
/// ignore case.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let x: String = std::iter::from_fn(|| a.next_if(char::is_ascii_digit)).collect();
                let y: String = std::iter::from_fn(|| b.next_if(char::is_ascii_digit)).collect();
                let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                a.next();
                b.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::ExpectedTrack;

    fn settings() -> AutomationSettings {
        AutomationSettings {
            formats: ["flac", "mp3"].map(str::to_owned).to_vec(),
            min_bitrate: 192,
            duration_tolerance_secs: 3,
            ..AutomationSettings::default()
        }
    }

    fn shared(path: &str, ext: &str, duration: Option<u32>) -> SharedFile {
        let lossless = ext == "flac";
        SharedFile {
            path: path.to_owned(),
            size: 1_000_000,
            bitrate: if lossless { Some(900) } else { Some(320) },
            duration,
            sample_rate: lossless.then_some(44_100),
            bit_depth: lossless.then_some(16),
        }
    }

    /// `count` files `01 x.<ext>`… in `dir`, track `n` lasting `180 + n` seconds.
    fn folder(user: &str, dir: &str, ext: &str, count: usize) -> SearchResponse {
        SearchResponse {
            user: user.to_owned(),
            free_slot: true,
            upload_speed: 1_000_000,
            files: (1..=count)
                .map(|n| {
                    let duration = 180 + u32::try_from(n).unwrap();
                    shared(&format!("{dir}\\{n:02} x.{ext}"), ext, Some(duration))
                })
                .collect(),
            locked_files: Vec::new(),
        }
    }

    fn release(tracks: usize) -> Expected {
        Expected {
            album: "Album".to_owned(),
            artist: "Artist".to_owned(),
            date: "1999".to_owned(),
            tracks: (1..=tracks)
                .map(|n| ExpectedTrack {
                    title: format!("T{n}"),
                    number: u32::try_from(n).unwrap(),
                    disc: 1,
                    length: Some(Duration::from_secs(180 + n as u64)),
                    recording_id: None,
                })
                .collect(),
        }
    }

    /// A release of discs with the given track counts; track `n` of any disc lasts `180 + n`.
    fn discs(counts: &[usize]) -> Expected {
        let mut expected = release(0);
        for (disc, count) in (1..).zip(counts) {
            expected.tracks.extend((1..=*count).map(|n| ExpectedTrack {
                title: format!("D{disc} T{n}"),
                number: u32::try_from(n).unwrap(),
                disc,
                length: Some(Duration::from_secs(180 + n as u64)),
                recording_id: None,
            }));
        }
        expected
    }

    /// One user's folders, each `(directory, tracks)`, in one response.
    fn shelf(user: &str, folders: &[(&str, usize)]) -> SearchResponse {
        let mut response = folder(user, "unused", "flac", 0);
        for (dir, count) in folders {
            response
                .files
                .extend(folder(user, dir, "flac", *count).files);
        }
        response
    }

    fn no_history(_: &str) -> Delivery {
        Delivery::default()
    }

    fn criterion<'a>(candidate: &'a CandidateRecord, name: &str) -> &'a ScorePoint {
        candidate
            .reasons
            .iter()
            .find(|reason| reason.criterion == name)
            .unwrap()
    }

    #[test]
    fn best_first_and_rejected_last() {
        let responses = vec![
            folder("mp3guy", "m\\Artist - Album", "mp3", 9),
            folder("flacguy", "f\\Artist - Album", "flac", 9),
            folder("bigguy", "b\\Artist - Album", "flac", 22),
        ];
        let ranked = rank(&responses, &release(9), &settings(), &no_history);
        let order: Vec<_> = ranked
            .iter()
            .map(|c| (c.rank, c.username.as_str()))
            .collect();
        assert_eq!(order, [(1, "flacguy"), (2, "mp3guy"), (3, "bigguy")]);
        assert!(ranked[0].rejected.is_none() && ranked[1].rejected.is_none());
        assert_eq!(ranked[2].rejected.as_deref(), Some("22 ≠ 9 tracks"));
        assert!(ranked.iter().all(|c| c.state == CandidateState::Pending));
        assert_eq!(ranked[0].directory, "f\\Artist - Album");
        assert_eq!(ranked[0].files.len(), 9);
        let total: i32 = ranked[0].reasons.iter().map(|r| r.points).sum();
        assert_eq!(total, ranked[0].score);
        assert!(ranked[0].score > ranked[1].score);
    }

    #[test]
    fn reasons_are_readable() {
        let ranked = rank(
            &[folder("u", "d", "flac", 9)],
            &release(9),
            &settings(),
            &|_| Delivery {
                succeeded: 2,
                failed: 1,
            },
        );
        let candidate = &ranked[0];
        assert_eq!(criterion(candidate, "format").detail, "FLAC 16/44.1");
        assert_eq!(criterion(candidate, "format").points, 40);
        assert_eq!(criterion(candidate, "bitrate").detail, "16-bit 44.1 kHz");
        assert_eq!(criterion(candidate, "tracks").detail, "9 of 9 tracks");
        assert_eq!(criterion(candidate, "tracks").points, 20);
        assert_eq!(
            criterion(candidate, "durations").detail,
            "9 of 9 within 3 s"
        );
        assert_eq!(criterion(candidate, "durations").points, 20);
        assert_eq!(criterion(candidate, "slot").points, 10);
        assert_eq!(criterion(candidate, "speed").detail, "976 KB/s");
        assert_eq!(
            criterion(candidate, "history").detail,
            "2 delivered, 1 failed"
        );
        assert_eq!(criterion(candidate, "history").points, 6 - 5);
    }

    #[test]
    fn wrong_track_count_rejects() {
        let ranked = rank(
            &[folder("u", "d", "flac", 4)],
            &release(3),
            &settings(),
            &no_history,
        );
        assert_eq!(ranked[0].rejected.as_deref(), Some("4 ≠ 3 tracks"));
        assert_eq!(criterion(&ranked[0], "tracks").points, 0);
    }

    #[test]
    fn duration_out_of_tolerance_rejects() {
        let mut response = folder("u", "d", "flac", 3);
        // Track 3 should last 3:03.
        response.files[2].duration = Some(252);
        let ranked = rank(&[response], &release(3), &settings(), &no_history);
        assert_eq!(ranked[0].rejected.as_deref(), Some("track 3: 4:12 ≠ 3:03"));

        // Inside the tolerance is fine, and files without a duration add nothing.
        let mut response = folder("u", "d", "flac", 3);
        response.files[0].duration = Some(184);
        response.files[1].duration = None;
        let ranked = rank(&[response], &release(3), &settings(), &no_history);
        assert!(ranked[0].rejected.is_none());
        let durations = criterion(&ranked[0], "durations");
        assert_eq!(durations.detail, "2 of 3 within 3 s");
        assert_eq!(durations.points, 20 * 2 / 3);
    }

    #[test]
    fn unlisted_format_rejects() {
        let ranked = rank(
            &[folder("u", "d", "wav", 3)],
            &release(3),
            &settings(),
            &no_history,
        );
        assert_eq!(
            ranked[0].rejected.as_deref(),
            Some("WAV is not an accepted format")
        );
        assert_eq!(criterion(&ranked[0], "format").points, 0);
    }

    #[test]
    fn low_bitrate_rejects() {
        let mut response = folder("u", "d", "mp3", 3);
        response.files[1].bitrate = Some(128);
        let ranked = rank(&[response], &release(3), &settings(), &no_history);
        assert_eq!(ranked[0].rejected.as_deref(), Some("128 kbps < 192 kbps"));
        assert_eq!(criterion(&ranked[0], "bitrate").detail, "128–320 kbps");

        // Zero accepts any bitrate.
        let mut response = folder("u", "d", "mp3", 3);
        response.files[1].bitrate = Some(64);
        let open = AutomationSettings {
            min_bitrate: 0,
            ..settings()
        };
        assert!(
            rank(&[response], &release(3), &open, &no_history)[0]
                .rejected
                .is_none()
        );
    }

    #[test]
    fn excluded_phrases_drop_files_and_folders() {
        let mut response = folder("u", "d\\KARAOKE edition", "flac", 3);
        response.files.extend(folder("u", "d\\ok", "flac", 3).files);
        let with_phrase = AutomationSettings {
            excluded_phrases: vec!["karaoke".to_owned(), "  ".to_owned()],
            ..settings()
        };
        let ranked = rank(&[response], &release(3), &with_phrase, &no_history);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].directory, "d\\ok");
    }

    #[test]
    fn open_want_takes_any_count_and_ignores_other_files() {
        let mut response = folder("u", "d", "flac", 12);
        for name in ["cover.jpg", "album.cue", "rip.log", "info.nfo"] {
            response
                .files
                .push(shared(&format!("d\\{name}"), "jpg", None));
        }
        let ranked = rank(&[response], &Expected::default(), &settings(), &no_history);
        assert_eq!(ranked.len(), 1);
        assert!(ranked[0].rejected.is_none());
        assert_eq!(ranked[0].files.len(), 12);
        assert_eq!(criterion(&ranked[0], "tracks").detail, "12 tracks");
        assert!(ranked[0].reasons.iter().all(|r| r.criterion != "durations"));
    }

    #[test]
    fn only_the_main_format_is_kept() {
        let mut response = folder("u", "d", "flac", 9);
        response.files.extend(folder("u", "d", "mp3", 9).files);
        let ranked = rank(&[response], &release(9), &settings(), &no_history);
        assert_eq!(ranked.len(), 1);
        assert!(ranked[0].rejected.is_none());
        assert!(ranked[0].files.iter().all(|f| f.path.ends_with(".flac")));
    }

    #[test]
    fn folders_split_by_user_and_directory() {
        let mut response = folder("u", "d\\one", "flac", 3);
        response
            .files
            .extend(folder("u", "d\\two", "flac", 3).files);
        let other = folder("v", "d\\one", "flac", 3);
        let ranked = rank(&[response, other], &release(3), &settings(), &no_history);
        assert_eq!(ranked.len(), 3);
    }

    #[test]
    fn files_are_in_natural_path_order() {
        let mut response = folder("u", "d", "flac", 0);
        for n in [10, 2, 1, 9] {
            response
                .files
                .push(shared(&format!("d\\{n} t.flac"), "flac", None));
        }
        let ranked = rank(&[response], &Expected::default(), &settings(), &no_history);
        let names: Vec<_> = ranked[0].files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            names,
            ["d\\1 t.flac", "d\\2 t.flac", "d\\9 t.flac", "d\\10 t.flac"]
        );
    }

    #[test]
    fn slot_speed_and_name_order_equal_scores() {
        let mut slow = folder("b", "d", "flac", 3);
        slow.upload_speed = 100_000;
        let mut queued = folder("a", "d", "flac", 3);
        queued.free_slot = false;
        queued.upload_speed = 1_000_000_000;
        let fast = folder("d", "d", "flac", 3);
        let mut same = folder("c", "d", "flac", 3);
        same.upload_speed = fast.upload_speed;
        let ranked = rank(
            &[slow, queued, fast, same],
            &Expected::default(),
            &settings(),
            &no_history,
        );
        let users: Vec<_> = ranked.iter().map(|c| c.username.as_str()).collect();
        // `a` is the fastest but has no free slot; `c` and `d` tie on everything but the name.
        assert_eq!(users, ["c", "d", "b", "a"]);
    }

    #[test]
    fn history_moves_a_peer() {
        let responses = [
            folder("good", "d", "flac", 3),
            folder("bad", "d", "flac", 3),
        ];
        let ranked = rank(&responses, &release(3), &settings(), &|user| {
            if user == "bad" {
                Delivery {
                    succeeded: 0,
                    failed: 9,
                }
            } else {
                Delivery {
                    succeeded: 9,
                    failed: 0,
                }
            }
        });
        assert_eq!(ranked[0].username, "good");
        assert_eq!(criterion(&ranked[0], "history").points, 10);
        assert_eq!(criterion(&ranked[1], "history").points, -15);
    }

    #[test]
    fn keeps_at_most_max_kept_usable_first() {
        let mut responses: Vec<SearchResponse> = (0..60)
            .map(|n| folder(&format!("u{n:02}"), "d", "flac", 3))
            .collect();
        responses.push(folder("bad", "d", "wav", 3));
        let ranked = rank(&responses, &release(3), &settings(), &no_history);
        assert_eq!(ranked.len(), MAX_KEPT);
        assert!(ranked.iter().all(|c| c.rejected.is_none()));
        assert_eq!(ranked.last().map(|c| c.rank), Some(50));
    }

    #[test]
    fn locked_files_and_paths_without_a_folder_are_ignored() {
        let mut response = folder("u", "d", "flac", 3);
        response
            .locked_files
            .push(shared("d\\locked.flac", "flac", None));
        response.files.push(shared("loose.flac", "flac", None));
        let ranked = rank(&[response], &release(3), &settings(), &no_history);
        assert_eq!(ranked[0].files.len(), 3);
        assert!(ranked[0].rejected.is_none());
    }

    #[test]
    fn sibling_disc_folders_are_one_candidate() {
        let response = shelf("u", &[("m\\Album\\CD 2", 4), ("m\\Album\\CD1", 5)]);
        let ranked = rank(&[response], &discs(&[5, 4]), &settings(), &no_history);
        // The two halves alone cannot be the 9-track release, so only the whole is offered.
        assert_eq!(ranked.len(), 1);
        let whole = &ranked[0];
        assert!(whole.rejected.is_none(), "{:?}", whole.rejected);
        assert_eq!(whole.directory, "m\\Album");
        assert_eq!(whole.files.len(), 9);
        let order: Vec<_> = whole.files.iter().map(|f| f.path.as_str()).collect();
        assert!(
            order[..5].iter().all(|path| path.contains("CD1")),
            "{order:?}"
        );
        assert!(
            order[5..].iter().all(|path| path.contains("CD 2")),
            "{order:?}"
        );
        assert_eq!(criterion(whole, "tracks").detail, "9 of 9 tracks");
        assert_eq!(criterion(whole, "durations").detail, "9 of 9 within 3 s");
    }

    #[test]
    fn disc_folders_go_by_disc_number_not_by_name() {
        let response = shelf(
            "u",
            &[
                ("a\\Disc 10 - Rarities", 1),
                ("a\\Disc 2", 1),
                ("a\\disk1", 1),
            ],
        );
        let ranked = rank(&[response], &Expected::default(), &settings(), &no_history);
        let whole = ranked.iter().find(|c| c.directory == "a").unwrap();
        let folders: Vec<_> = whole
            .files
            .iter()
            .map(|f| f.path.rsplit('\\').nth(1).unwrap())
            .collect();
        assert_eq!(folders, ["disk1", "Disc 2", "Disc 10 - Rarities"]);
        // An open want keeps each disc as a candidate too: none is rejected for its count.
        assert_eq!(ranked.len(), 4);
    }

    #[test]
    fn folders_that_are_not_discs_are_not_merged() {
        let not_discs = shelf(
            "u",
            &[
                ("m\\Album\\Bonus", 3),
                ("m\\Album\\Extras", 3),
                ("m\\Album\\Discography", 3),
                ("m\\Album\\CD", 3),
            ],
        );
        let ranked = rank(&[not_discs], &Expected::default(), &settings(), &no_history);
        assert_eq!(ranked.len(), 4);
        assert!(ranked.iter().all(|c| c.files.len() == 3));

        // One disc folder is not a set; neither are discs of different parents or users.
        let lone = shelf("u", &[("m\\Album\\CD1", 3)]);
        let apart = shelf("v", &[("m\\One\\CD1", 3), ("m\\Two\\CD2", 3)]);
        let other_user = shelf("w", &[("m\\Album\\CD2", 3)]);
        let ranked = rank(
            &[lone, apart, other_user],
            &Expected::default(),
            &settings(),
            &no_history,
        );
        assert_eq!(ranked.len(), 4);
        assert!(ranked.iter().all(|c| c.files.len() == 3));

        // The same disc number twice does not make two discs.
        let twice = shelf("u", &[("m\\Album\\CD1", 3), ("m\\Album\\CD 1 (again)", 3)]);
        let ranked = rank(&[twice], &Expected::default(), &settings(), &no_history);
        assert_eq!(ranked.len(), 2);
    }

    #[test]
    fn a_one_disc_release_does_not_merge_disc_folders() {
        let response = shelf("u", &[("m\\Album\\CD1", 3), ("m\\Album\\CD2", 3)]);
        let ranked = rank(&[response], &release(3), &settings(), &no_history);
        assert_eq!(ranked.len(), 2);
        assert!(ranked.iter().all(|c| c.rejected.is_none()));
        assert!(ranked.iter().all(|c| c.files.len() == 3));
    }

    #[test]
    fn a_set_with_the_wrong_total_is_rejected_and_the_halves_that_fit_stay() {
        // 3 + 3 against a release of 3 + 4 tracks: the whole is short, and so is CD2; CD1 is
        // not a candidate for a 7-track release either.
        let response = shelf("u", &[("m\\Album\\CD1", 3), ("m\\Album\\CD2", 3)]);
        let ranked = rank(&[response], &discs(&[3, 4]), &settings(), &no_history);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].directory, "m\\Album");
        assert_eq!(ranked[0].rejected.as_deref(), Some("6 ≠ 7 tracks"));
    }

    #[test]
    fn disc_folder_names() {
        for (name, disc) in [
            ("CD1", 1),
            ("cd 2", 2),
            ("CD-03", 3),
            ("Disc 1", 1),
            ("DISC_2", 2),
            ("Disk2", 2),
            ("disk 10", 10),
            ("Disc 1 - Title", 1),
            ("CD2 (Bonus)", 2),
            ("  CD 1  ", 1),
        ] {
            assert_eq!(disc_number(name), Some(disc), "{name}");
        }
        for name in [
            "CD",
            "Disc",
            "Discography",
            "Discovery 1",
            "CD1a",
            "CD123",
            "CD0",
            "Album CD1",
            "1",
            "",
            "Disc One",
        ] {
            assert_eq!(disc_number(name), None, "{name}");
        }
    }

    #[test]
    fn helpers() {
        assert_eq!(khz(44_100), "44.1");
        assert_eq!(khz(96_000), "96");
        assert_eq!(khz(22_050), "22.05");
        assert_eq!(minutes(252), "4:12");
        assert_eq!(speed_points(0), 0);
        assert_eq!(speed_points(u32::MAX), SPEED_POINTS);
        assert!(speed_points(500_000) > speed_points(100_000));
    }
}
